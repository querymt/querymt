# Proposal

## Why

`[agent.delegation] max_parallel` is enforced by one semaphore per profile runtime, so every session of a profile shares the same slots. With the built-in `coder-team` profile (`max_parallel = 2`) four sessions working at once had their delegations wait 138 to 344 seconds for delegations of other sessions to finish. While a delegation waits it has no child session, and the desktop shows nothing about the wait: the delegate tool call already reads as completed ("has been queued"), the delegate pill looks like a link, and clicking it only expands or collapses the card. When the child is finally created, minutes later and often while the user is looking at another session, the one-time child link can be lost, so the pill stays inert.

The limit exists so that one orchestrator's coders do not repeat each other's discovery and conflict on merge (see `coder_team.toml`). That reason is per parent session; sharing slots across unrelated sessions is an accident of where the semaphore lives.

## What Changes

- **BREAKING (config behaviour):** `[agent.delegation] max_parallel` (and its deprecated alias `[quorum] max_parallel_delegations`) limits the delegations that run at once **per parent session** instead of per runtime. Delegations of different sessions no longer wait for each other. Key names, type, default (5) and validation are unchanged. The built-in `coder-team` profile keeps `max_parallel = 2`, now per session.
- **ACP (additive):** while a delegation has no child session yet, the delegate tool call carries the delegation's stage in `_meta.querymt.delegation` (`{ "delegationId", "stage" }`, stage `queued` or `executing`), sent when the delegation is accepted and on each stage change until the child is announced. A delegation that ends without a child (failed or cancelled, also while it waits for a slot) gets one last such update with `stage: null`, so clients stop showing it as waiting; the tool call's status is not touched. Load snapshots carry the same state for such delegate tool calls in a new `delegateToolCallUpdates` list, so a session opened later shows it.
- **ACP (fix):** the child session reference on a delegate tool call is sent once the tool call id is known, not lost when the first announcement had no tool call id.
- **Session view (`querymt-agent-session-core`, additive typeshare field):** a tool call entry holds the delegation stage of its pending delegation (`delegationStage`), cleared when the child is linked, the tool call fails, or an update carries `stage: null`. Child-session links and pending stages from a load also apply to delegate tool calls that only arrive later in an older-history page. A live update that carries only a pending stage or only a child reference, for a tool call the view does not hold, no longer adds an empty tool call; it is kept and applied when the tool call enters the view.
- **Desktop (`querymt-gpui`):** the delegate pill shows the delegation's state: `queued` (waiting for one of this session's delegation slots, with a tooltip naming `[agent.delegation] max_parallel`), `starting` (running, child not created yet), or the link to the child session. A pill without a child never toggles the card when clicked.
- Docs (`configuration.md`, `delegation.md`, runtime knowledge) and CHANGELOG state that the limit is per parent session.
- Review follow-ups: the slot size stays a validated `NonZeroUsize` with one source of truth; stage strings come from `DelegationStage`'s serde form and the `_meta` keys are shared constants; small code cleanups listed in tasks group 6.

## Non-goals

- No profile-wide or agent-wide cap on concurrent delegations. A cap for provider rate limits can be added later as a separate key.
- No queue position or slot count in the UI ("2 of 2 in use, 1st in line"); only the state is shown.
- The delegate tool's result text and its tool call status (completed once queued) stay as they are.
- No change to how mobile or the web dashboard render delegations beyond what they get from the session core for free.
- ACP history replay (`session/load` answered by replaying history instead of a load snapshot) does not carry the pending stage. Replay is built from the journal, where `queued` is never recorded, and generic replay clients such as `qmacp` keep today's view: the delegate tool call, then the child once it exists. Live updates and load snapshots carry the stage.
- The planned removal of `querymt/session/delegationUpdate` and `delegationUpdates` (change `adopt-acp-subagents-cursors-usage`, task 4.6) is not done here; this change does not use them on the client.

## Capabilities

### New Capabilities
- `desktop-delegation-status`: how QueryMT Desktop shows a delegate tool call's delegation state (queued, starting, linked) and what clicking its pill does.

### Modified Capabilities
- `agent-delegation`: parallel delegation slots are per parent session; a delegate tool call reports the stage of a delegation that has no child yet, live and in load snapshots, and that it ended without one; the child reference is not lost when the tool call id arrives late.
- `agent-configuration`: `[agent.delegation] max_parallel` is described as a per-parent-session limit.
- `session-view-state`: tool calls hold a pending delegation's stage; child links and pending stages, from a load or live, apply to delegate tool calls that enter the view later.

## Impact

- **Packages:**
  - `querymt-agent-runtime` (features `remote,oauth,plugin-loaders,api`): `delegation/core.rs` (per-session slots), `acp/shared.rs` (delegate tool call `_meta`, announcement fix), `session/load_snapshot.rs` (`delegateToolCallUpdates`), config docs on `config/delegates.rs` and `config/quorum.rs`.
  - `querymt-agent-protocol-types`: `SessionLoadSnapshot` gains `delegate_tool_call_updates` (serialized `delegateToolCallUpdates`, default empty); shared constants for the `_meta.querymt.delegation` keys.
  - `querymt-agent-session-core`: `ToolCallEntry.delegation_stage` (typeshare, additive), snapshot and history-page handling.
  - `querymt-gpui`: delegate pill states in `ui/session_view.rs`, projection of the new field.
  - `querymt-agent` (facade, `dashboard-server`): no code change expected; built and tested downstream.
- **Public surfaces:** config behaviour of `max_parallel` (**BREAKING**); ACP `_meta.querymt.delegation` on delegate tool calls (additive); load snapshot field `delegateToolCallUpdates` (additive); typeshare `ToolCallEntry.delegationStage` (additive; `SCHEMA_VERSION` unchanged because old readers ignore it). No session DB schema, hook, middleware, Extism or Python binding changes.
- **Downstream:** `querymt-mobile-ffi` and the web dashboard read `ToolCallEntry` through typeshare and see the new optional field.
