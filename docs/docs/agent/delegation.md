# QueryMT Agent - Delegation System

The delegation system enables multi-agent workflows where a root agent can delegate tasks to specialized member agents. This allows for division of labor and specialized expertise.

Every runtime has one **root agent** and a **roster** of members it can delegate to. A plain agent is a runtime with an empty roster. The delegation service runs in every runtime whose root may call the `delegate` tool, whichever way the runtime was configured (`[agent]` with `[[delegates]]`, the deprecated `[quorum]`, or the Rust builder).

## Overview

Delegation allows agents to:
- **Delegate tasks** to specialized agents
- **Coordinate work** across multiple agents
- **Verify results** from delegates
- **Run in parallel** multiple delegations
- **Route to remote agents** via mesh networking

## Architecture

```mermaid
flowchart TD
    R["Root agent<br/>(Analyzes task, decides which member to use)"]
    S["Delegation service<br/>(Manages delegation lifecycle, owned by the root)"]
    RO["Roster<br/>(Members, listed in the delegate tool)"]
    D1["Member 1<br/>(Coder)"]
    D2["Member 2<br/>(Tester)"]

    R -->|"Delegation Request"| S
    S --> RO
    RO --> D1 & D2
```

All members are built on the runtime's event stream, so a member's activity reaches the client that owns the parent session.

### Where the agent list appears

The list of agents the root can delegate to lives in the `delegate` tool, not in a middleware or in the conversation. The tool holds the roster and renders it in its definition on every turn:

- each member's ID, name, description, capabilities and default isolation, in ID order;
- `target_agent_id` as an `enum` of the member IDs when the roster is not empty.

The tool validates `target_agent_id` against the same roster when it is called. The order is stable, so the definition (and the provider's prompt cache) changes only when the roster changes.

Only a root with delegation enabled is offered `delegate`. Member agents are not: a member's tool list never contains `delegate`, so members cannot delegate further. A root whose `tools` selection excludes `delegate` has no delegation service and no `delegate` tool.

## Configuration

### Enabling Delegation

Delegation is on whenever the root agent's `tools` select `delegate` (or are empty). Its settings are under `[agent.delegation]`:

```toml
[agent]
provider = "anthropic"
model = "claude-sonnet-4-5-20250929"
tools = ["delegate", "read_tool", "shell"]

[agent.delegation]
verification = false  # Optional: enable verification
```

### Defining Delegates

```toml
[[delegates]]
id = "coder"
provider = "anthropic"
model = "claude-sonnet-4-5-20250929"
description = "Coder agent that implements code changes"
capabilities = ["coding", "filesystem", "shell"]
tools = ["edit", "write_file", "shell", "read_tool", "glob"]

system = """You are a coder agent. Implement the requested changes
efficiently and correctly. Focus on writing clean, maintainable code."""

[delegates.execution]
max_steps = 200
```

### Root Agent Configuration

```toml
[agent]
provider = "anthropic"
model = "claude-sonnet-4-5-20250929"
tools = ["delegate", "read_tool", "shell", "glob"]

system = """You are a planner agent. Your role is to:
1. Analyze user requests
2. Decide if delegation is needed
3. Choose the appropriate delegate
4. Provide clear instructions to delegates
5. Review and integrate delegate results"""
```

## Session-Scoped Delegate Models (ACP)

A delegate's profile configuration supplies its default model. A parent session can
explicitly override that model for **future delegations**, without changing the
profile, another parent session, or a child that is already running. The override
is read during child setup, before its first prompt; a change racing with setup
is not guaranteed to affect that already-starting child.

### Read assignments

Check `querymt/capabilities` for `querymt/session/delegateModels` and
`querymt/session/setDelegateModel`. Call:

```json
{"method":"querymt/session/delegateModels","params":{"session_id":"parent-session-id"}}
```

An illustrative result is:

```json
{
  "version": 1,
  "reasoning_effort_supported": true,
  "session_id": "parent-session-id",
  "profile_id": "quorum",
  "revision": 2,
  "durable": true,
  "editable": true,
  "assignments": [
    {
      "agent_id": "coder",
      "name": "Coder",
      "description": "Writes code",
      "model": {"model_id": "provider/model", "node_id": "mesh-node-id"},
      "source": "override",
      "configured_default_model_id": "provider/default-model",
      "reasoning_effort": "high"
    }
  ],
  "orphaned_overrides": []
}
```

- `model` is the stored override, or `null` to inherit. It is returned even if the
  model has disappeared from the current catalog or its node is offline.
- `source` is `override` or `profile_default`. A failed read is **unknown**, not
  proof of inheritance. Do not substitute a recent/default catalog entry.
- `configured_default_model_id` is the local delegate's configured provider/model,
  also included by `querymt/profile/agents`. It may be `null` for a remote delegate.
  It is **not** a resolved Mesh route, a runtime availability guarantee, or the model
  that generated an existing child's messages.
- `reasoning_effort_supported` is true when the additive setter/readback field is
  available. Clients must hide reasoning controls when an older backend omits it.
- `reasoning_effort` is `null` to inherit the parent session at delegation time, or
  `auto`, `low`, `medium`, `high`, or `max` for an explicit role override.
- `orphaned_overrides` contains `{agent_id, model, reasoning_effort}` entries for
  removed profile roles. Model can be `null` for reasoning-only overrides. They
  remain visible and can be explicitly cleared; reads never delete them.
- `editable` is false for delegated child sessions. User-created forks can own
  independent assignments. The session must have a valid persisted profile binding;
  no prior actor load is required.

Reads do not set models, replay client preferences, or create session actors.

### Change one assignment

```json
{
  "method": "querymt/session/setDelegateModel",
  "params": {
    "session_id": "parent-session-id",
    "agent_id": "coder",
    "model_id": "provider/model",
    "node_id": "mesh-node-id",
    "reasoning_effort": "high",
    "expected_revision": 2
  }
}
```

The response includes `version`, `session_id`, `agent_id`, confirmed `model`,
`reasoning_effort`, `revision`, and `durable`. Every write must include `model_id`;
omitting it is `InvalidParams`. Omit `node_id` (or use `null`) for a local model.
Reset the model with an explicit `model_id: null` and no node. The optional
`reasoning_effort` field preserves the existing setting when omitted, clears it back
to parent-session inheritance when null, and accepts `auto`, `low`, `medium`, `high`,
or `max`. Snake-case request fields also accept their camelCase aliases. An empty
node string is rejected rather than silently selecting local execution.

Use the revision from readback to avoid lost updates. A stale write fails without
changing anything. The ACP error code is `-32020`, not `InvalidParams`
(`-32602`), with this error data:

```json
{
  "code": "delegate_assignment_conflict",
  "expected_revision": 2,
  "actual_revision": 3,
  "message": "Delegate assignments changed; refresh before retrying"
}
```

Refresh and let the user review a conflict; do not blindly retry. Writes to an
unchanged value keep the revision. The revision covers all roles in that parent
session; a changed role increments it once. Multiple setter calls are not an atomic
bulk operation: retain per-role confirmations and handle partial failure before
sending a new session's first prompt.

Older clients may omit `expected_revision`; their writes are unconditional but
atomically preserve other roles and any omitted reasoning setting. SQLite stores one
revision row per parent session and one relational override row per configured role;
there are no JSON assignment blobs. Deleting a parent cascades to its assignments. A
user fork copies assignments independently with revision zero; delegated children do
not inherit that assignment map.

### Notifications and recovery

On changes, stdio and WebSocket event streams send the advertised
`querymt/session/delegateModelsChanged` invalidation hint:

```json
{"method":"querymt/session/delegateModelsChanged","params":{"version":1,"session_id":"parent-session-id","revision":3}}
```

Notifications use existing session event routing/ownership rules. They are not a
cross-process database watcher or a guaranteed event for every commit: the write
and event publication are separate. Always read back on reconnect and refresh on
focus when other processes may write. The returned state, not an event history scan, is authoritative.

Delegation updates and load snapshots also expose `selectedModelId` and
`selectedProviderNodeId` once a child has been configured. These optional fields
come from that child's confirmed control state immediately before the fork event
and first prompt. Older fork events omit them. Use them for historical execution
provenance; do not rewrite them from today's parent assignment settings.

Custom `SessionStore` implementations that do not implement durable assignments
retain the legacy in-memory path. They report `durable: false` and `revision: null`,
and reject an `expected_revision`. Do not promise persistence or compare-and-swap
for those backends. Legacy in-memory overrides are not automatically migrated;
clients must explicitly apply any desired saved setup.

### Testing and database isolation

Profile tests must inject temporary or in-memory storage into `AgentInfra`; the
profile manager and its runtimes must use the same isolated storage. `storage: None`
means **use the normal user database**, not an in-memory test database.

As defense in depth, run tests with a fresh `QMT_SESSIONS_DB`, `QMT_HOME`, and
`HOME`, and use a filesystem sandbox that hides the real home and other worktrees.
Never launch development builds against a live sessions database to test migrations.
The delegate-assignment migration is `0017_delegate_assignments`, after the event
source identity and remote sync progress migrations already present on `main`.

## Changing agents while running

The members the root agent can delegate to (its *roster*) can change while the
runtime is running, from Rust (`Agent::add_member`, `Agent::remove_member`) and over
ACP. The `delegate` tool lists the current roster, so the next turn of every session
sees the change.

**Changes are not persisted.** The roster is rebuilt from configuration and the
`.agents` directory on every start, and when a profile's runtime is rebuilt. A member
added while running is gone after a restart, and a configured member that was removed
is back, with `generation` 0.

Check `querymt/capabilities` for the three methods and the notification. All of them
accept an optional `profileId` (or `profile_id`). With it, the request applies to that
profile's runtime only; an unknown profile fails. Without it, the request applies to
the connected runtime.

### List

```json
{"method":"querymt/agents/list","params":{}}
```

```json
{
  "generation": 2,
  "agents": [
    {
      "id": "coder",
      "name": "coder",
      "description": "Writes code",
      "capabilities": ["coding"],
      "origin": "config",
      "location": "local"
    },
    {
      "id": "gpu",
      "name": "GPU",
      "description": "Remote GPU agent",
      "capabilities": [],
      "origin": "runtime",
      "location": "remote"
    }
  ]
}
```

`agents` is ordered by ID. `origin` is `config` (a `[[delegates]]`, `[[remote_agents]]`
or builder entry), `protocol` (a `.agents` target) or `runtime` (added while running).
`location` is `local` or `remote`. Listing never builds or starts a member. `generation`
starts at 0 and increases by one for every successful add or remove.

### Add

`agent` is an object tagged by `kind`. A local member takes the keys of a
`[[delegates]]` entry, except `peer`:

```json
{
  "method": "querymt/agents/add",
  "params": {
    "agent": {
      "kind": "local",
      "id": "reviewer",
      "provider": "anthropic",
      "model": "claude-sonnet-4-20250514",
      "description": "Reviews changes",
      "capabilities": ["review"],
      "system": "You review code. Be brief.",
      "tools": ["read_tool", "search_text"]
    }
  }
}
```

A local member can also select the `repo_knowledge_*` tools and override the profile's
automatic repository knowledge delivery for itself. Both need
`[agent.repository_knowledge] enabled = true` on the runtime; see
[Repository Knowledge](repository_knowledge.md#delegates):

```json
{
  "method": "querymt/agents/add",
  "params": {
    "agent": {
      "kind": "local",
      "id": "scout",
      "provider": "anthropic",
      "model": "claude-haiku-4-5",
      "tools": ["read_tool", "repo_knowledge_query", "repo_knowledge_get"],
      "repository_knowledge": {"delivery": {"orientation": true, "max_cards": 1}}
    }
  }
}
```

A remote member takes the keys of a `[[remote_agents]]` entry and needs a running
mesh. The peer is not contacted when the member is added:

```json
{
  "method": "querymt/agents/add",
  "params": {
    "profileId": "quorum",
    "agent": {
      "kind": "remote",
      "id": "gpu",
      "name": "GPU",
      "description": "Remote GPU agent",
      "peer": "gpu-server"
    }
  }
}
```

The response is the new generation, with `profileId` when the request had one:

```json
{"generation": 3, "profileId": "quorum"}
```

The request fails, naming the cause and leaving the roster unchanged, when:

- delegation is disabled (the root agent's `tools` do not select `delegate`);
- `id` is blank, or already used (the error names the existing member's origin);
- the description has an unknown key, an unknown `kind` or an unknown middleware type;
- a local member sets `peer` (only configured delegates can use peer routing);
- a remote member is added to a runtime without a running mesh;
- a local member is `isolated` and the runtime has no workspace service;
- a local member selects a `repo_knowledge_*` tool and `[agent.repository_knowledge] enabled`
  is not `true` (the error names the member, the tool and the key);
- a local member's `repository_knowledge` has an unknown key (only `delivery` is accepted,
  with `orientation`, `index_context`, `max_cards`, `max_tokens` and `max_bytes`);
- a `system` part names a file. The runtime does not read files on a client's behalf;
  send the prompt text instead;
- a local member has `vars`, literal values included. Only the loaded configuration
  declares [template variables](configuration.md#template-variables-agentvars), so a
  client can neither declare a var nor make the runtime read a file, an environment
  variable or a command's output for it. The error names the member. A member added this
  way, like a `.agents` profile, sees none of the configuration's `[agent.vars]`:
  `{{ vars.x }}` in its system prompt renders as empty text.

`${VAR}` in `api_key` is **not** expanded for members added this way, so a client
cannot send an environment secret to an endpoint it chose.

### Remove

```json
{"method":"querymt/agents/remove","params":{"id":"coder"}}
```

Any member can be removed, whatever its origin. A delegation already running on it
finishes. New delegations to that ID fail as an unknown agent. Removing an ID that is
not in the roster fails. The response is `{"generation": n}`.

### Notification

Every successful add or remove sends one notification to every connected client; a
failed request sends nothing:

```json
{"method":"querymt/agents/changed","params":{"generation":3,"removed":"coder","profileId":"quorum"}}
```

`added` or `removed` names the member the change concerned, so a client does not need to
list again to learn what happened. The replies to `querymt/agents/add` and
`querymt/agents/remove` carry the same fields.

`profileId` is present when the change was made to a profile's runtime. Treat the
notification as an invalidation hint and call `querymt/agents/list` for the state.

## Delegation Lifecycle

### 1. Delegation Request

The planner decides to delegate and creates a delegation request.

If hooks are enabled, `pre_delegation` runs before the delegation is recorded. It can block the delegation entirely or rewrite fields such as `target_agent_id`, `objective`, `context`, `constraints`, `expected_output`, and `isolation`. The hook input also carries the request's `handoff_from` (or `null`); it is read-only.

The planner-side tool result is updated when a delegation is blocked, so the model sees `Delegation blocked by hook: ...` instead of a misleading queued message.

The delegation request shape is:

```rust
pub struct Delegation {
    pub public_id: String,              // Unique delegation ID
    pub target_agent_id: String,        // Which delegate to use
    pub objective: String,              // What needs to be done
    pub context: Option<String>,        // Additional context
    pub constraints: Option<String>,    // Constraints to follow
    pub expected_output: Option<String>,// Expected result format
    pub task_id: Option<String>,        // Associated task ID
    pub planning_summary: Option<String>,// Summary of planning conversation
    pub verification_spec: Option<VerificationSpec>, // Optional verification
    pub isolation: DelegationIsolation, // Resolved execution workspace policy
}
```

`isolation` is the resolved execution-workspace policy: `shared` (legacy behavior — the delegate runs in the parent's checkout) or `isolated` (a private managed Git worktree seeded from the parent's current code state; see [Git Worktree Workspaces](worktrees.md)). The `delegate` tool accepts an optional `isolation` argument (`inherit` | `isolated` | `shared`); `inherit` resolves from the parent session — isolated parents isolate every delegate by default, local parents keep shared execution. Explicit `shared` overrides on isolated parents are disclosed as shared execution, and a requested isolation that cannot be satisfied fails the delegation instead of falling back to sharing.

Each `[[delegates]]` entry may also set `isolation = "inherit" | "isolated" | "shared"` (default `inherit`) — the configured analogue of the tool argument. Precedence is: an explicit non-`inherit` value on the `delegate` tool call, then the target delegate's configured value, then inheritance from the parent session's execution mode. The resolved policy and where it came from (`request`, `delegate_config` or `inherited`) are persisted with the delegation and disclosed in the tool result. `isolated` requires `[agent.workspace] enabled = true` and is rejected at load/build time otherwise. See [Git Worktree Workspaces](worktrees.md).

#### Running in an earlier delegate's worktree: `handoff_from`

The `delegate` tool also accepts an optional `handoff_from`: the id of an earlier **isolated** delegation of the same session. The new delegate then runs in *that delegation's existing worktree*, with its edits present, instead of a new or shared checkout. Ownership of the worktree moves to the new delegate session before it runs (the same compare-and-swap transfer as `/worktree handoff`), the previous owner becomes read-only (`owner_transferred`), and no worktree is allocated: files, branch, index, baseline and earlier results are unchanged. This is how a `reviewer` takes over a `coder`'s work and fixes it in place.

When the work is being continued, the new delegate starts with the previous owner's latest compaction summary (its first exchange, before the delegation prompt, no model request): the previous owner is a delegate of this session and its delegation failed or was cancelled, or it ran the same agent as the new delegate. A different agent after a completed delegation (a reviewer after a coder) starts without it. Read the details in [Delegating to a successor](worktrees.md#delegating-to-a-successor-handoff_from).

- `handoff_from` is a string and cannot be combined with `isolation = "shared"` (rejected as an invalid request; nothing is queued). It always resolves to isolated execution.
- The delegation **fails before the delegate runs**, leaving ownership, files and the previous owner's access unchanged and allocating nothing, when the id is unknown (error names the id), was not made by this session (`not_parent_session`), has no isolated worktree (`no_isolated_workspace`, for example a shared delegation), the worktree is not ready (`workspace_not_ready`), its owner has a running turn or queued input, or its delegation has not ended yet (verification, summary and result capture run after the delegate's turn) (`owner_active`; the owner is never interrupted), or is not hosted locally (`owner_not_local`). The failure text names the code.
- A worktree keeps the name of the delegation that created it. Pass that id (the first one) as `handoff_from` for every later round, and to `accept_delegation_result`; the id of a delegation that itself ran by handoff has no worktree of its own. The completion text of a delegate that ran by handoff tells you which id to accept with. Acceptance requires the run that published the result to be complete, so the latest result of a completed reviewer is accepted even if the coder that created the worktree failed or was cancelled.
- The delegate session starts without copied history (pass what it needs in `context`). It is a delegate of the requesting session (fork origin `delegation`), hidden from listings like every delegate.
- `handoff_from` is carried on the `delegation_requested` event and, read-only, in the `pre_delegation` hook input. A hook can block a handoff but cannot redirect it. The tool result discloses that the delegate runs in the existing worktree of that delegation.

See [Delegating to a successor](worktrees.md#delegating-to-a-successor-handoff_from) for the sequence and failure handling.

### 2. Session Creation

The orchestrator creates a new session for the delegate:

```rust
// Planner creates delegation session
let (session_id, session_ref) = target_agent
    .create_delegation_session(cwd)
    .await?;
```

### 3. Context Injection

The planner's context is injected into the delegate session.

If hooks are enabled, `delegation_start` runs just before the delegate begins work. This hook is observe-only: it cannot block execution, but its `additional_context` is appended to the child session planning context.

The planner's context is injected into the delegate session:

```rust
// Planning summary is injected via kameo message
session_ref
    .set_planning_context(planning_summary)
    .await?;
```

#### Cost of the planning summary

Generating the planning summary is a paid request made by the **parent**. It is recorded in the parent session's cost accounting with the `delegation_summary` purpose and charged to the **parent cycle that requested the delegation**, even when the summary finishes after the parent has started a newer cycle. The delegated child's own generation is recorded under the child session and is never charged to the parent a second time.

- The summary uses its own configured provider and model, so its billing class and pricing come from that provider, not from the parent's.
- A refusal, truncated or empty summary still incurs whatever usage the provider reported; that cost is retained even though the summary is discarded.
- A timeout or transport failure leaves the cost uncertain rather than zero.
- When no provider request is made (the parent history already ends in a compaction summary, or is below the summarization threshold), nothing is recorded.
- If the accounting record cannot be written, the summary is skipped and the delegation proceeds without it. No paid request is made without a recorded start.

### 4. Task Execution

The delegate receives the task and begins execution:

```
Delegate receives:
  - Objective: "Add user authentication"
  - Context: [Planning summary]
  - Constraints: "Use JWT, follow security best practices"
  - Expected Output: "Working authentication with tests"

Delegate:
  - Analyzes requirements
  - Reads existing code
  - Implements changes
  - Writes tests
```

### 5. Result Collection

The delegate's work is collected.

If hooks are enabled, `post_delegation` runs after the delegate summary is extracted. This hook is observe-only and can append context to the summary that gets injected back into the planner session.

The delegate's work is collected:

```rust
// Get delegate's history
let history = session_ref.get_history().await?;

// Extract summary
let summary = extract_session_summary_from_history(&history);
```

### 6. Verification (Optional)

If verification is enabled, the result is verified:

```rust
if let Some(verification_spec) = &delegation.verification_spec {
    let passed = verification_service
        .verify(verification_spec, context)
        .await?;
    
    if !passed {
        // Delegation failed verification
        // Error is reported to planner
    }
}
```

### 7. Result Injection

The result is injected back into the planner session.

If a delegation fails, `delegation_failure` runs before the failure message is injected back into the planner. This hook is also observe-only and can append remediation context to the planner-visible failure message.

The result is injected back into the planner session:

```rust
let message = format_delegation_completion_message(
    &delegation.public_id,
    &summary
);

planner_session.prompt(message).await?;
```

## Delegation Hooks Summary

| Hook | Matcher | Behavior |
|---|---|---|
| `pre_delegation` | target agent regex | Block or rewrite the delegation before it is recorded |
| `delegation_start` | target agent regex | Observe start and append planning context for the child session |
| `post_delegation` | target agent regex | Observe completion and append context to the injected summary |
| `delegation_failure` | target agent regex | Observe failure and append context to the injected failure message |

See the [Hooks Guide](hooks.md) for JSON payloads, schemas, and output examples.

## Delegation Status

| Status | Description |
|--------|-------------|
| `Pending` | Delegation requested, waiting to start |
| `Running` | Delegate is working on the task |
| `Complete` | Delegate finished successfully |
| `Failed` | Delegate encountered an error |
| `Cancelled` | Delegation was cancelled |

### Delegations of an exited process

A delegation that is `requested` or `running` while the process that ran it has
exited would otherwise stay open forever. When a local parent session is loaded
(a load snapshot, or the session's actor starting), each such delegation that no
live process runs ends `failed`, with one `delegation_failed` event that says
the process running the delegation exited. If the delegate ran in an isolated
worktree that is still retained, the reason also names the worktree and the
`handoff_from` id that continues it. A delegation counts as run when the loading
process executes it; when a live process holds its delegation lease (the process
that executes it takes the lease when it accepts the request and keeps it until
the final status is written, so setup, result capture and a remote child are
covered); or when the run lease of its child session or of its parent session is
held. A delegation of a dead process therefore stays open while a run of its
parent is live, and is closed by the next load after that. A delegation in a
remote-hosted parent is left to its host. Two processes that load the session
after the exit close the delegation once. Its child session is marked resolved,
as for every other ending.

The final status of a delegation and its terminal event are one database
transaction, for every way a delegation can end, so neither is ever recorded
without the other. The child session is resolved right after it, once. If the
process is killed in that instant the child stays open; resolve it by hand. A
load never resolves the child of a delegation that already ended, and the
resolution of a closed delegation's child skips one you reopened meanwhile, so a
child you reopened stays open. (A remote owner running an earlier version does
not make that check.)

**Upgrading.** Earlier versions wrote the status and the event separately. The
upgrade of the session database records the missing event of each delegation
that ended without one. Versions before the delegation lease take none; a load
by this version leaves their delegations alone only while the parent's or the
child's run is live. Stop older QueryMT processes that use the same session
database before starting this one.

Known window: only the time before the request is accepted, that is before the
listener has checked that the request belongs to its profile and has taken the
lease. A `requested` delegation whose parent's run has already ended, but whose
request the listener has not accepted yet, can be closed by a load of the parent
in another process.

If the lease file cannot be taken because of an I/O error, also after a few
attempts, the delegation ends `failed` with that error before it starts: run
without its lease, it could be closed by a load in another process and its
result lost. On a file system without file locks no process can take a lease, so
delegations run without one and no load closes them.

## Verification

### Verification Types

```rust
pub enum VerificationType {
    // Run a shell command and check exit code
    ShellCommand { command: String },
    
    // Check if a file exists
    FileExists { path: String },
    
    // Check if file contains specific content
    FileContains { path: String, content: String },
    
    // Custom verification logic
    Custom { spec: serde_json::Value },
}
```

### Example Verification

```toml
# In delegate configuration
[[delegates]]
id = "coder"
# ... other config

# Verification spec in delegation request
verification_spec = {
    verification_type = "shell_command",
    command = "cargo check && cargo test"
}
```

## Delegation Parameters

### Wait Policy

Controls how the root agent waits for delegate results:

```toml
[agent.delegation]
wait_policy = "any"  # "all" | "any"
wait_timeout_secs = 600  # longest a running delegate may stay silent; 0 = no limit
```

- **any**: Continue when first delegate completes
- **all**: Wait for all delegates to complete

The wait itself has no timer. It ends when delegations finish, when the user
steers, or when the run is cancelled.

A steer (new user input) during the wait suspends it: the model answers the
steer while the delegations keep running. Their results are delivered before a
later model request, and a run never ends while a suspended delegation is still
running: it waits for it, then hands the result to the model.

### Stalled delegates

While a delegate runs, the runtime watches its session. Every event it emits
(streamed output, tool calls, tool progress) restarts a clock of
`wait_timeout_secs`. When the delegate stays silent for that long, the
delegation is cancelled (status `cancelled`; what becomes of an isolated
worktree is in the `reason`, see below) and
the `delegation_cancelled` event carries a `reason`, for example
`no delegate activity for 600s (wait_timeout_secs = 600); last event snapshot_start 600s ago`.
The parent's wait message includes it. The last event named is whatever the
delegate emitted last: for a tool call that hangs it is usually
`tool_call_start`, or `snapshot_start` when snapshots are enabled and the tool
can change files; both are sent before the tool runs.

- Each delegation has its own clock. It starts when the prompt is handed to the
  delegate, so time spent queued for a parallel slot does not count.
- Time spent waiting for the user to answer a permission request or question
  does not count. The clock restarts with the delegate's next event.
- The limit applies under both wait policies and whether or not the parent is
  waiting at that moment. Nothing is sent to any model.
- A tool call that is silent for longer than the limit is cancelled too. The
  built-in `shell` tool reports progress while a command runs, so a long quiet
  command (a build, a test run) does not count as silent; it is bounded by its
  own `timeout_secs` instead (see [Shell Tool](configuration.md#shell-tool)). The
  shell tool reports progress every 10 seconds, so keep `wait_timeout_secs`
  clearly above that (a few multiples of it at least): a limit at or just above
  10 seconds can cancel a delegate before its first progress report. Raise
  `wait_timeout_secs` if an MCP tool of yours stays silent for longer. `0` turns
  the watchdog off.
- The `reason` also says what became of an isolated delegate's worktree, read
  when the delegation ends. A worktree with changes, or one the cleanup could
  not remove, is kept, and when it can be continued the reason names the
  delegation to pass as `handoff_from`; otherwise (archived, failed, still being
  provisioned or removed, without an owner, its checkout directory gone, or not
  readable) it says why a handoff is not possible and names the workspace id. A fresh worktree the
  delegate never changed (at its baseline commit on its managed branch, nothing
  uncommitted, untracked or ignored) is removed, and the reason then says a
  retry starts from a new one. The cleanup is best effort.
  `cancel_grace_secs`, counted from when the delegation is stopped, bounds the
  checks that decide it: reading the worktree, stopping the delegate and waiting
  for its session to be created all count. A worktree not found unchanged
  within it is kept. Once the checks have passed, the removal itself runs to its
  end. A worktree taken over by `handoff_from` is never removed.
- A delegate that keeps emitting events is never cancelled by the watchdog.

### Parallel Delegations

```toml
[agent.delegation]
max_parallel = 5
```

`max_parallel` is the number of delegations **one parent session** may run at
once. The limit is per session, not per runtime or profile:

- Further delegations of that session wait, in request order, until one of its
  running delegations ends. Delegations of other sessions never wait for them.
- A delegate that delegates is its own parent session and has its own slots, so
  nested delegates do not compete with their parent's slots.
- A delegation that waits has no child session yet. Clients show it as
  `queued` on its delegate tool call until a slot is free, then `starting`, then
  a link to the child session.
- The wait does not count towards the silence limit (see the watchdog above).

For a stricter limit, lower `max_parallel`. There is no cap across sessions.

### Grace Period

```toml
[agent.delegation]
cancel_grace_secs = 5
```

How long a cancelled delegation may take to stop on its own. A delegation
that is still working after that (in setup, verification or a call that does
not take the cancellation) is cut off. Either way it is reported cancelled,
with what became of its worktree, unless it completed first.

## Remote Delegation

Delegates can run on remote mesh nodes:

```toml
# Mesh configuration
[mesh]
enabled = true
listen = "/ip4/0.0.0.0/tcp/9000"

[[mesh.peers]]
name = "gpu-server"
addr = "/ip4/192.168.1.100/tcp/9000"

# Remote delegate
[[delegates]]
id = "remote-coder"
provider = "anthropic"
model = "claude-sonnet-4-5-20250929"
description = "Coder on GPU server"
peer = "gpu-server"  # Routes LLM calls to remote node
tools = ["edit", "write_file", "shell"]
```

When `peer` is specified:
- LLM calls are routed to the remote node
- Tool execution happens locally
- Enables "remote model, local session" pattern

### Remote Agents

An agent that runs on a mesh peer is declared with `[[remote_agents]]` and joins the same agent list as local delegates:

```toml
[[remote_agents]]
id = "gpu-coder"
name = "GPU Coder"
description = "Coder running on GPU server with fast model"
peer = "gpu-server"
capabilities = ["gpu", "fast-model"]
```

The peer is resolved on the first delegation, not at startup:

- The agent is listed whether or not its peer is reachable.
- Delegating to an unreachable peer fails with an error naming the peer.
- The delegation succeeds once the peer appears, without a restart.
- Activity and interaction requests from the remote session reach the client that owns the parent session, and answers go back through the root.
- The remote session is a delegation child: it is not listed as a user session.

See [Mesh Networking](mesh.md#remote-agents) for the mesh side.

## Subagents over ACP

A client that advertises `clientCapabilities.subagents` sees every delegation as a subagent of the parent session. Each delegation event updates one folded state per delegation, which maps to a `subagent_update` on the parent session:

| Delegation state | `state` | `_meta.querymt` | `capabilities` |
|---|---|---|---|
| Requested (no child yet) | no update | | |
| Forked, executing | `running` | | `cancel` |
| Verifying, finalizing, cancel requested | `running` | `stage` | `cancel` |
| Completed, failed, cancelled | `idle` | stage cleared | `null` (cancel withdrawn) |

The title is the target agent id and the description is the objective. The confirmed model id, provider node id and the lifecycle timestamps always go in `_meta.querymt`.

```mermaid
sequenceDiagram
    participant Parent as Parent session
    participant C as Client (subagents)
    Parent->>C: tool_call (delegate, completed)
    Parent->>C: subagent_update(c1, running, cancel)
    Parent->>C: tool_call_update(content: session c1)
    Note over C: events of c1 may now flow
    Parent->>C: subagent_update(c1, running, stage=verifying)
    alt completed
        Parent->>C: subagent_update(c1, idle, capabilities=null)
    else failed or cancelled
        Parent->>C: subagent_update(c1, idle, capabilities=null)
        Parent->>C: tool_call_update(status=failed)
    end
```

- **Before the child exists.** A delegation that waits for a [parallel slot](#parallel-delegations) has no child, so no `subagent_update`. Its delegate tool call carries the stage in `_meta.querymt.delegation` (`{ "delegationId", "stage" }`) of a `tool_call_update` that has no other field: `queued` while it waits for a slot, `executing` once it holds one. The update is sent when the delegation is accepted and on each stage change, and stops once the child is announced. A delegation that ends without a child (it fails, or is cancelled while it waits) gets one last update with `"stage": null`, so clients stop showing it as waiting; the tool call's status is not changed. Load snapshots carry the same updates in `delegateToolCallUpdates`. Replayed history (`session/load` without a load snapshot) does not carry the stage.
- **Announce first.** The announcement precedes any event of the child. For a child hosted on another mesh node, whose events can arrive before the fork event, the connection announces the child on the first event it sees.
- **Tool call status.** The delegate call completes when the delegation is accepted, not when the child finishes. A delegation that fails or is cancelled sends a final `failed` update for that call. The child's outcome is otherwise reported through the child's state and the result injected into the parent.
- **Cancelling.** While the delegation runs, the child advertises `cancel`. `session/cancel` for the child session cancels the delegation (the delegation is cancelled, the call is reported `failed` and the child becomes `idle`). The cancel is routed from the node that observed the delegation; a node that did not observe it treats the request as a plain session cancel.
- **Load.** `session/load` replays one `subagent_update` per child ahead of the history that references it. Load snapshots carry the same latest updates in `subagentUpdates`, merged with the live state of running delegations.

The wire shape is described in the [API reference](api_reference.md#subagent-updates-for-delegations).

## Delegation Events

Agents emit events during delegation:

```rust
pub enum AgentEventKind {
    // Delegation lifecycle
    DelegationRequested { delegation: Delegation },
    SessionForked {
        parent_session_id: String,
        child_session_id: String,
        target_agent_id: String,
        origin: ForkOrigin,
        fork_point_type: ForkPointType,
        fork_point_ref: String,
        instructions: String,
    },
    DelegationCompleted {
        delegation_id: String,
        result: Option<String>,
    },
    DelegationFailed {
        delegation_id: String,
        error: String,
    },
    DelegationCancelled {
        delegation_id: String,
    },
}
```

## Programmatic Delegation

### Creating a Delegation

```rust
use querymt_agent::prelude::*;
use agent_client_protocol::Delegation;

let delegation = Delegation {
    public_id: uuid::Uuid::new_v4().to_string(),
    target_agent_id: "coder".to_string(),
    objective: "Implement user authentication".to_string(),
    context: Some("Project uses JWT for authentication".to_string()),
    constraints: Some("Follow security best practices".to_string()),
    expected_output: Some("Working auth with tests".to_string()),
    task_id: None,
    planning_summary: None,
    verification_spec: None,
    // `Inherit` (default): isolated parents isolate delegates, local parents
    // share. Use `Shared` or `Isolated` to force a mode.
    isolation: DelegationIsolation::Inherit,
};

// Request delegation
agent.delegate(delegation).await?;
```

### Subscribing to Delegation Events

```rust
let mut events = agent.subscribe_events();

while let Ok(event) = events.recv().await {
    match event.kind() {
        AgentEventKind::DelegationRequested { delegation } => {
            println!("Delegation requested: {}", delegation.objective);
        }
        AgentEventKind::DelegationCompleted { delegation_id, result } => {
            println!("Delegation {} completed: {:?}", delegation_id, result);
        }
        AgentEventKind::DelegationFailed { delegation_id, error } => {
            println!("Delegation {} failed: {}", delegation_id, error);
        }
        _ => {}
    }
}
```

## Error Handling

### Common Errors

| Error | Cause | Resolution |
|-------|-------|------------|
| `AgentNotFound` | Delegate not registered | Register delegate with correct ID |
| `SessionCreationFailed` | Cannot create delegate session | Check delegate configuration |
| `VerificationFailed` | Verification check failed | Fix the issue or adjust verification |
| `Timeout` | Delegation took too long | Increase timeout or optimize task |
| `Cancelled` | Delegation was cancelled | Retry or handle cancellation |

### Error Classification

The system classifies delegation errors:

```rust
// Patch Application Failure
// → Use read_tool to see current file state
// → Verify context lines match actual file

// Verification Failure  
// → Read verification error output
// → Fix compilation/test errors

// Invalid Working Directory
// → Do NOT specify workdir in patches
// → Verify file paths are correct

// Too Many Retries
// → Current approach not working
// → Try different strategy
```

## Best Practices

### When to Delegate

**Good candidates for delegation:**
- Well-defined, isolated tasks
- Tasks requiring specific expertise
- Parallelizable work
- Tasks with clear success criteria

**Poor candidates for delegation:**
- Highly ambiguous requirements
- Tasks requiring deep context
- Interactive, multi-turn tasks
- Tasks needing human judgment

### Writing Good Delegation Requests

1. **Clear objective**: Be specific about what needs to be done
2. **Relevant context**: Include necessary background information
3. **Explicit constraints**: List any requirements or restrictions
4. **Expected output**: Describe what success looks like
5. **Verification criteria**: If applicable, specify how to verify

### Planning for Delegation

1. **Break down tasks**: Split complex tasks into smaller delegations
2. **Order dependencies**: Plan delegation sequence
3. **Set expectations**: Clearly communicate goals to delegates
4. **Review results**: Always review delegate output before integrating

## Examples

### Simple Delegation

```toml
# The agent delegates coding tasks to coder
[agent]
tools = ["delegate"]

[[delegates]]
id = "coder"
tools = ["edit", "write_file", "shell"]
```

User: "Add a new API endpoint"
Planner: Delegates to coder with task details
Coder: Implements the endpoint
Planner: Reviews and integrates the changes

### Parallel Delegation

```toml
[[delegates]]
id = "frontend-coder"
tools = ["edit", "write_file"]

[[delegates]]
id = "backend-coder"
tools = ["edit", "write_file", "shell"]
```

User: "Implement feature X"
Planner: Delegates frontend to frontend-coder, backend to backend-coder
Both delegates work in parallel
Planner: Integrates both results

### Verification Example

```toml
[[delegates]]
id = "coder"
# ...

# Verification in delegation request
verification_spec = {
    verification_type = "shell_command",
    command = "cargo test --lib"
}
```

## Troubleshooting

### Delegation Not Starting

1. Check the delegate is in the roster: `Agent::has_subagents()` is true when the root has members, and `Agent::delegate(id)` returns a member by ID
2. Verify delegate configuration is valid
3. Check for middleware errors
4. Review logs for delegation events

### Delegate Not Completing

1. Check delegate has necessary tools
2. Verify delegate can access required files
3. Check for infinite loops in delegate logic
4. Review timeout settings

### Verification Failing

1. Check verification command is correct
2. Verify delegate made expected changes
3. Adjust verification criteria if too strict
4. Review delegate output for issues

## Related Documentation

- [Configuration Guide](configuration.md) - Delegation configuration
- [Mesh Networking](mesh.md) - Remote delegation
- [API Reference](api_reference.md) - Delegation types
- [Agent Modes](agent_modes.md) - Mode-aware delegation