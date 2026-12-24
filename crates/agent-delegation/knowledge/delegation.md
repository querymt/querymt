---
id: agent-delegation
title: Delegation lifecycle
description: How the root agent's delegation request is claimed, run in a child session (optionally in an isolated worktree), summarized, verified, completed, cancelled or stopped as stalled, and how the parent waits for it.
tags: delegation, roster, orchestrator, worktree, isolation, cancellation, watchdog, stall
knowledge_paths: ["crates/agent-delegation/src/*.rs", "crates/agent-core/src/delegation/*.rs"]
knowledge_sources: ["crates/agent-delegation/src/core.rs", "crates/agent-delegation/src/roster.rs", "crates/agent-delegation/src/watchdog.rs", "crates/agent-core/src/delegation/model_overrides.rs", "crates/agent-kernel/src/agent/execution/wait.rs", "crates/agent-config/src/config/delegates.rs"]
---

# Delegation lifecycle

The root agent hands work to a delegate through the `delegate` tool. The execution loop
(`crates/agent-kernel/src/agent/execution/tool_calls.rs`) resolves the delegation's
isolation (`inherit` becomes `isolated` or `shared`, using the tool call, then the delegate's
configured value, then the parent's execution mode), records the delegation and emits
`DelegationRequested`. Everything after that is done by the `DelegationOrchestrator` in
`crates/agent-delegation/src/core.rs`, which therefore only sees `Isolated` or
`Shared`. Configuration
fields are described in the agent-config note; user documentation is
`docs/docs/agent/delegation.md`.

## Pieces

- `DelegationOrchestrator`: built by `DelegationOrchestrator::new(&root, roster, &settings, cwd)`
  for one root (held as a `Weak<LocalAgentHandle>`; event sink, store, tool registry and hooks
  are the root's). Listens for delegation events on the `EventFanout` (`start_listening`), owns
  the map of active delegations and `DelegationSlots`: one semaphore per parent session, each
  sized by `max_parallel_delegations`, created on demand and dropped when idle. Optional
  parts are added with builder methods (`with_summarizer`, `with_budget_cap`,
  `with_budget_pricing`, ...).
- `DelegationOrchestratorConfig`: `cwd`, `run_verification`, `wait_policy`,
  `wait_timeout` (`Option<Duration>`: the silence limit of the stall watchdog), `cancel_grace_secs`,
  `max_parallel_delegations`, built from the configured `DelegationSettings`
  (`config/delegates.rs`) by `DelegationOrchestratorConfig::new`, which maps
  `wait_timeout_secs = 0` to `None` and caps larger values at `MAX_WAIT_TIMEOUT` (one year).
  The orchestrator never writes into the parent's history: results reach the parent only
  through its delegation wait (see "How the parent waits").
- `AgentRoster` (`roster.rs`): the members the root can delegate to, each with its `AgentInfo`
  (description, capabilities, configured isolation), origin (`config`, `protocol`, `runtime`)
  and location (local handle or remote node). Members are built on first use and the roster
  can change while the runtime runs; the `delegate` tool and the orchestrator read the same
  snapshot.
- Repository knowledge per member (`member.rs`): `available_local_tool_names` accepts the four
  `repo_knowledge_*` names for every local member; `MemberBuildSpec::check_against` rejects an
  inheriting member that selects one while the runtime has no repository registry
  (`RosterError::RepositoryKnowledgeDisabled`), and the config loader does the same at load
  time. `MemberBuildSpec::repository_delivery` (from `[delegates.repository_knowledge.delivery]`)
  reaches the member's `KernelContext::repository_delivery()` through `inherit_runtime`. All
  members share the runtime's one registry; protocol (`.agents`) targets get none.
- Template variables per member (`member.rs`): `MemberBuildSpec::template_vars` holds a
  configured delegate's merged `vars` (built in `from_delegate_config`) and reaches the member's
  `AgentConfigBuilder::with_template_vars`. Members added at runtime or from `.agents` have
  none; `MemberSpec::check_external` refuses a spec that carries `vars`
  (`RosterError::VarsNotAccepted`).
- `DelegationSummarizer` (`summarizer.rs`): optional LLM call that writes an implementation
  brief from the parent history.
- `DelegateModelOverrideStore` (`agent-core/src/delegation/model_overrides.rs`): per
  (parent session, agent id) model and reasoning-effort overrides.

## Admission

On `DelegationRequested` (`handle_envelope`):

1. When the orchestrator has a `profile_id`, the parent session's profile binding is read
   (up to 3 attempts). A session owned by another profile is ignored. An unbound session is
   ignored with an error log. If the owner cannot be read, the delegation is failed.
2. `claim_delegation` moves the record to claimed. Only transient storage errors are retried
   (3 attempts total). `AlreadyClaimed` and terminal states are ignored, so duplicate events
   run a delegation once; `NotFound` emits `DelegationFailed`.
3. The target must be registered with a handle, otherwise the delegation fails.
4. A task is spawned but waits on a start signal until it is registered in
   `active_delegations`; if shutdown began meanwhile it is aborted and failed. Then it takes a
   permit from its parent session's semaphore, so delegations of one session beyond
   `max_parallel_delegations` queue per session; sessions never wait for each other, and a
   delegate that delegates is its own parent session. The wait for the permit is raced against
   the delegation's cancellation: a delegation cancelled while queued never runs and is
   reported cancelled. A drop guard in the task removes the session's idle semaphore from the
   map on every exit path. After the permit, `admit_delegation` derives the authority the run
   executes under (from the stored origin; a peer's grant may restrict it), also raced against
   the cancellation.

## Execution (`execute_delegation`)

In order:

1. **Isolation gate.** `Isolated` fails closed when there is no workspace service or the target
   does not support local workspaces. Requested isolation never falls back to shared
   execution, and no child session is created.
2. **Parent reasoning effort** is read from the parent's session LLM config at this moment;
   a missing or unreadable config fails the delegation.
3. **Parent cwd** is resolved through `WorkspaceService::resolve_session_cwd` (the durable
   workspace binding wins over the stored row). Failure to resolve fails the delegation; the
   child is never launched into a source checkout as a fallback.
4. **Isolated workspace** is allocated before the child session exists
   (`allocate_for_delegation`, under the parent's mutation gate for baseline capture only).
   The child's cwd is then its own workspace, never the parent's checkout.
5. **`delegation_start` hook** runs against the real execution root; its additional context is
   appended to the planning context.
6. **Child session** is created through the roster member (`MemberAgent::create_isolated_delegation_session`
   or `create_delegation_session`; a remote member opens it through the owning root). A session
   in an isolated worktree (fresh or a handoff) is created by `spawn_workspace_session` on a
   task of its own (see "Stalled delegates"), which also records the child, takes the checkout
   hold and announces a handoff. If creation fails, a fresh workspace is marked failed and
   retained, not left Ready (a handed-over one already had an owner and is left as it was).
   The child inherits the parent's UI bridge route when local.
   When the child takes over an existing owner's checkout (a handoff), the ownership transfer
   is announced on the previous owner's stream afterwards (best effort) with no slash-command
   record: a delegation is not a command the session typed, unlike `/worktree handoff`.
   A handoff seeds the child with the previous owner's compaction summary (`handoff_summary_seed`) only
   when that owner is a delegate of this session whose delegation failed, was cancelled or ran the same
   agent. A summary the owner worked past is labelled as such. One written from a shortened history
   (it carries a `<summary_coverage>` note) also gets a `<handoff_coverage>` block from
   `summary_fit::for_handoff`: its transcript is not readable from the child, because `session_history`
   searches only the calling session, so the missing material has to be brought forward by an operator
   authorized to replay the previous owner.
7. With a `profile_id`, the child's runtime binding is persisted; a failure tears down the
   child session and fails the delegation.
8. **Routing and model.** A routing-table policy with a resolved peer sets the child's provider
   node. Then overrides are resolved (`DelegateModelOverrideStore::resolve`: durable
   assignments in the session store win even if empty, the in-memory cache is only a
   fallback). A model override is applied with `set_session_model`; reasoning effort is applied
   afterwards because a model change rebuilds the LLM config. With no reasoning override the
   child inherits the parent's effort. Any failure here tears down the child and fails.
9. `SessionForked` (origin delegation) is emitted through `DelegationProgress::announce_child`,
   including the confirmed model. The announcement is one-shot and built from the `ForkLink`
   set when the delegation is registered. A run that fails or is cut off after the child exists
   but before this point has the child announced, without a model, by its terminal step (or by
   the settlement of a late creation), so every child that exists is linked to its delegation
   in the parent's journal.
10. **Planning summary.** If a summarizer is configured, parent history is summarized, saved
    with `set_delegation_planning_summary`, and injected as `<planning-context>` through
    `set_planning_context`. The summary is charged to the cycle that requested the
    delegation. A refused (price cap) or failed summary is skipped; the delegate still runs.
11. **Prompt.** The child is prompted with `build_delegation_prompt`; the call is raced against
    a stop future (`prompt_or_stop`): the cancellation token, or the stall watchdog (see
    "Stalled delegates"). The prompt is polled first, so a prompt that finishes in the same
    poll as a stop keeps its result.

## Outcomes

- **Cancelled** (requested, or stopped as stalled; at any phase of the run): `cancel_delegation`
  cancels the child's turn, moves status `Running` to `Cancelled` and emits
  `DelegationCancelled`. Its `reason` is the stall report for a stall, plus, when the delegate
  had an isolated worktree, a note on what became of it (retained, or removed because it was
  unchanged; see "Stalled delegates"). The retained workspace location (if any) is also
  announced as a hook notice. Nothing is integrated. A stall is therefore reported as a
  cancellation, not a failure.
- **Stop reason other than `EndTurn`** (context limit, max turns, refusal): failure
  ("stopped prematurely"), because the output is likely incomplete.
- **Prompt error:** failure.
- **`EndTurn`:** optional verification (`run_verification`, using a `VerificationSpec` built
  from the delegation, run in the delegate's own cwd; a delegation without a spec counts as
  passed). A failed verification fails the delegation. Otherwise the child history is turned
  into a summary (`extract_session_summary_from_history`), the `post_delegation` hook may append
  context, and for isolated runs `publish_result` captures the delegate's uncommitted work
  as a baseline-relative review artifact. A capture error is disclosed in the summary but
  never fails the delegation or removes the workspace. The summary says nothing was merged;
  integration is a separate `accept_delegation_result` step (which then retires the worktree
  per `after_accept`, through the root handle bound as `KernelContext::owner_host`, because
  the completed delegate's idle actor stays loaded and must be unloaded first). Status
  moves `Running` to
  `Complete` and `DelegationCompleted { result }` is emitted with the summary.
  The approval prompt of `accept_delegation_result` carries what it would integrate in
  `_meta.querymt.acceptReview` (`{ resultCommit, changedPaths: [{ path, kind }] }`,
  `accept_review` in `crates/agent-kernel/src/agent/execution/tool_calls.rs`), from
  `WorkspaceService::preview_acceptance` (`crates/agent-services/src/worktree/integrate.rs`;
  the service the worktree extension registers in the tool state, which the tool reads too):
  the read-only review of the one retained result the commit prefix names, for the session
  that created the delegation only. Without one (no
  managed workspaces, another session, no single match, a review error) the prompt has no
  review and the acceptance reports why.

The run (`execute_delegation_inner_unboxed`) only does the work and returns a `RunEnd`
(`Completed { summary }`, `Failed(Failure)` or `Stopped(StopCause)`); it reports nothing
itself. What it creates is recorded in `DelegationProgress` as it goes (the child session
and its actor once created, the isolated worktree from its allocation on).
`finish_delegation` is the single terminal step, run by the delegation's own task after the
run: `complete_delegation`, `fail_delegation` (runs the `delegation_failure` hook first: its
context is part of the reported error) or `cancel_delegation` (cleans up the worktree first:
the reason says what became of it). Each builds its whole terminal event, then ends the
delegation with `end_delegation`, then resolves the child through the one-shot
`DelegationProgress::resolve`. The task then leaves the active set, and its
`WorkflowActivity` ends (stage `None`) only after the terminal event.
`end_delegation` (`EventSink::end_delegation`, `EventJournal::append_delegation_end`) is the only
way a delegation ends: status and event in one transaction, from the expected statuses only, in
the parent stream's order. Losing the race (already cancelled, for example) writes and reports
nothing. Waits on another actor or node in the terminal step (stopping the child's
turn, resolving the child) are bounded by `TERMINAL_STEP_LIMIT` (30 s).

## Cancellation and shutdown

- `DelegationCancelRequested` requests the stage `CancelRequested` and cancels one
  delegation's token. A parent `Cancelled` event does the same for every active delegation
  of that session. Neither aborts or unregisters anything: the delegation's task does.
- `supervise_delegation` runs the run until it ends or, once its token is cancelled (or a
  peer's access is revoked, which cancels it), for at most `cancel_grace_secs` more; a run
  that outlasts that is dropped where it stands and ends as `Stopped(Requested)`. A run that
  fails after the cancellation was requested (a handoff or allocation refusing to start
  because of it) also ends as `Stopped(Requested)`; a completed run keeps its result. Every
  terminal step comes after it, so cutting a run off never loses its report, whatever phase
  it was in (setup, prompt, verification).
- A delegation cancelled while it waits for a slot or for its admission never runs and is
  reported cancelled.
- A run cut off inside its worktree allocation has not recorded the worktree;
  `cancel_delegation` finds it by the delegation id. A run cut off inside the creation of a
  shared delegate's session leaves that (never prompted) session unresolved.
- `cancel_active_delegations` (shutdown) sets `shutting_down`, cancels all tokens first, waits 1 second for
  all the tasks together, then aborts each and ends it `Cancelled` unless the task ended it (an end the
  task queued before the abort is still written, and first); the orchestrator ignores events afterwards.
  Shutdown is the only abort: `DelegationProgress::settle_if_ended` then resolves the child of an ended
  delegation (`settle_cancelled_child` for a cancelled one) unless the task already did. It first waits, without a limit and
  outside shutdown's grace period, for a session creation the abort left running, so a child
  made after the abort is announced, stopped, released and resolved rather than left running
  (`resolve` is one-shot, so a replay never undoes a reopen).
- `close_exited_delegations` (stage `SessionReconcile`, raised by a load of the parent) ends what a
  dead process left open. It judges nothing while the parent's run lease is held: that is the only sign
  of a worker without a delegation lease (an older version, or a lease it could not take). It resolves
  the child only of a delegation it closed itself and never looks at an ended one, so a repeat cannot undo
  a reopen; a process killed between the end and the child leaves the child open. Rows that earlier
  versions ended without an event got it from migration `0048_missing_delegation_ends`.

## Stalled delegates

`delegation/watchdog.rs` (`stalled`) watches one running delegation: a `BroadcastStream` over
the root's `EventFanout`, filtered to the child session, with `StreamExt::timeout`. Any child
event restarts the clock; `wait_timeout_secs` (`DelegationOrchestratorConfig::wait_timeout`,
`None` for 0) is the limit. A running `shell` call emits `ToolCallProgress` every 10 seconds, so
a long quiet command keeps the clock running and is bounded by its own `timeout_secs`; this
holds only while `wait_timeout_secs` is clearly above 10 s (a limit at or just above it can
fire before the first progress event, scheduling jitter included). On
expiry it skips the cancel while the delegate waits for the user
(pending-question map of a local delegate, or the last child event being
`PermissionRequested`/`ElicitationRequested` for a remote one). Otherwise it returns a
`StallReport`; the run returns `Stopped(StopCause::Stalled)` and `cancel_delegation` cancels
the child, marks the delegation `cancelled` and emits `DelegationCancelled` with the report as
`reason`. Besides it, only shutdown (see "Cancellation and shutdown")
emits `DelegationCancelled`. `cancel_delegation` first waits (at
most `TERMINAL_STEP_LIMIT`) for `DelegationProgress::creation`: the session of a worktree
delegate is created by `spawn_workspace_session` on a task of its own, so a run cut off by
`supervise_delegation` cannot leave the worktree's ownership half moved; the task records the
child, takes the checkout hold (`DelegationProgress::hold`, before it can wait on anything),
persists the child's profile route (`persist_delegate_runtime_binding` via `DelegateRoute`, so
a session that outlives a cut-off run restores under its profile, role and provider locks; a
failed write stops it and fails the creation) and announces a handoff itself. The run persists
the route only for sessions it creates outside a worktree. A creation that outlasts the wait is finished by
`settle_late_creation` (the same `settle_cancelled_child`): once the task ends, the session it
made is announced, stopped, its hold ended and the child resolved. Then it removes an isolated delegate's fresh worktree
when it is `Ready`, owned by the attempt's own child session (or by nobody), at its baseline
commit and clean (`remove_unchanged_workspace`: `WorktreeOps::remove_if_unchanged`, which checks
owner and lifecycle before stopping anything and again, with the content, under the exclusive
lease; every wait, the read of the workspace record and the two read-only content checks included
(`inspection_timeout` when the second runs out), ends at one deadline, `cancel_grace_secs` from the start of the terminal
step, so time spent stopping the child is not granted again, and only an already started
removal runs past it; never for a worktree taken over by `handoff_from`, nor when the creation
did not settle), and appends a note to the `reason` built from the worktree record read at that
moment (`workspace_note`, `WorktreeReading`): when the record's checkout directory no longer
exists (checked on disk, record left as it is) and its state would claim retained files
(`Ready`, `Failed`, `Archived`, `Missing`), it is reported missing with no handoff offered,
however far creation got; otherwise retained with the `handoff_from` id only when it
is `Ready` with an owner, otherwise why it cannot be continued (no owner, failed, archived,
provisioning, an interrupted removal, an unsettled creation with its current owner, a
`Missing` checkout, which promises no recovery of its files), that it was removed, or that its
state is unknown when the record cannot be read (never the old record's state). A failure gets
the same note from `fail_delegation_unboxed` (`DelegationFailureContext::workspace`), read after
the hold is released and the `delegation_failure` hook has run; the hook's `error` and
`error_type` see the error alone, without the note. A fresh worktree whose
session failed in `finalize_session` stays `Ready` under that stored, unloaded session, and a
handoff from it works (`failure_report_follows_the_worktrees_actual_state`).
The store writes and reads that report the delegation (the status claim, the worktree
record for the note) are not cut off by the deadline: they decide what is reported. The clock starts when
the prompt is sent, so queue time is not charged. The reason reaches the parent through
`match_wait_event` (live and journal recovery alike).

## How the parent waits

The parent's execution loop (`crates/agent-kernel/src/agent/execution/wait.rs`) enters a
delegation wait after the tool call. With `delegation_wait_policy = any` it resumes on the
first delegation outcome (completion, failure or cancellation); with `all` it waits for every
outstanding delegation. The wait has no timer of its own: it ends on outcomes, steering or
cancellation of the run. Stalled delegates are cancelled by the orchestrator (see "Stalled
delegates"), which surfaces to the wait as an ordinary cancellation outcome. New user steering
interrupts either wait and leaves the running delegations to be reconciled later
(`Turn::suspended_delegations`, read before every model request). A run never ends with suspended delegations: `Ending` moves them
back into a delegation wait, so their results reach the model.

The wait matches `DelegationCompleted`, `DelegationFailed` and `DelegationCancelled` for its
delegation ids (`match_wait_event`; terminals missed on the live stream are recovered from
the journal with `load_delegation_terminals`) and stores the outcome as a user message of
the run (`inject_wait_message`): the summary or error for one outcome
(`format_wait_outcome`, which adds `Reason:` for a cancellation that carries one), a
"Delegation batch completed" list for `all` (`format_wait_all_item`). This is the only way
a delegate's summary or failure enters the parent's history.

## Invariants

- A delegation is claimed once; duplicates are ignored.
- Isolated execution never silently degrades to the parent's checkout.
- An isolated workspace is allocated before its session and is retained, never auto-removed,
  on failure. On cancellation it is retained too, except a fresh worktree the delegate never
  changed (clean, no commit beyond its baseline, not taken over by `handoff_from`), which
  `cancel_delegation` removes so a retry starts clean.
- Delegate result capture and summaries never claim anything was integrated.
- A failed summary never fails a delegation.
- Model overrides are applied before reasoning effort.

Source: `crates/agent-delegation/src/core.rs`, `watchdog.rs`, `summarizer.rs`,
`crates/agent-core/src/delegation/model_overrides.rs`,
`crates/agent-kernel/src/agent/execution/wait.rs`.
