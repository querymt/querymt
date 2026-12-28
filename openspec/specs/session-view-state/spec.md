# session-view-state Specification

## Purpose

Turns the agent's session output (load snapshot, ACP session updates, older-history pages) and client observations into one deterministic conversation view with change reports, so every QueryMT client renders sessions the same way, as a native Rust library.

## Requirements

### Requirement: Session view from a load snapshot
Given a session load response that carries `querymt/sessionLoadSnapshot.v1`, the session view SHALL contain the conversation turns, tool calls with their arguments and results, compaction boundaries, usage and cost accounting, subagents, session cursors, pending inputs, the runtime status and the history paging state that the snapshot describes. A load response SHALL count as the end of history replay: updates applied after it continue from the state it describes.

#### Scenario: Full snapshot hydrates the conversation
- **WHEN** a load response with a complete snapshot of 3 prompts, their assistant replies and 4 tool calls is applied to an empty view
- **THEN** the view has 3 turns in history order, each with its prompt, its assistant text and its tool calls with final status
- **AND** the history paging state reports no older history

#### Scenario: Windowed snapshot takes whole-session state from the summary
- **WHEN** a windowed snapshot with `history.complete = false` and a `summary` is applied
- **THEN** token totals, the current model, pending inputs and child session links come from `summary`, and totals marked partial are reported as approximate
- **AND** the history paging state carries the `before` token and marks older history as available

#### Scenario: Replayed updates before a load response without a snapshot are kept
- **WHEN** replayed ACP session updates for 2 turns are applied, followed by a load response without `querymt/sessionLoadSnapshot.v1`
- **THEN** the view keeps the 2 replayed turns and takes config options and modes from the response

#### Scenario: Snapshot replaces replayed turns
- **WHEN** replayed ACP session updates are applied, followed by a load response whose snapshot describes the same session
- **THEN** the view's turns are the ones the snapshot describes, each appearing once

#### Scenario: Snapshot with an idle runtime keeps unfinished tool status
- **WHEN** a snapshot whose runtime status is idle contains a tool call with no result
- **THEN** the tool call keeps its last reported status and is not reported as the active tool call

### Requirement: Turns are agent runs
A turn SHALL be one agent run, as the agent defines it (`session-history-loading` / Turn boundaries), identified by the run's id. Content SHALL join the turn of the run id it carries, or, without one, the turn of the run the session's state reports as running. Steering prompts and compactions that happen during a run SHALL stay in that run's turn. When the agent reports no run ids at all (an older agent), a turn SHALL start at each user message and at each compaction outside a turn.

#### Scenario: Steering stays in the running turn
- **WHEN** a run's updates are followed by a steering user message carrying the same run id, then more agent output
- **THEN** the view holds one turn for the run, containing both user messages and all agent output in order

#### Scenario: Compaction during a run stays in the turn
- **WHEN** a `compaction_update` carrying a run id arrives while that run is the last turn
- **THEN** the compaction is an entry of that turn and no new turn starts

#### Scenario: Run without a prompt is its own turn
- **WHEN** the session reports a new run running and that run's agent output arrives with no user message
- **THEN** the view holds a new turn for that run containing the output

#### Scenario: Older agent without run ids
- **WHEN** updates without run ids are applied and no run state is reported
- **THEN** each user message starts a new turn

### Requirement: Live ACP session updates
ACP `session/update` notifications SHALL be applied in arrival order. Notifications for a different session id SHALL be ignored and reported as ignored.

#### Scenario: Streamed chunks merge into one assistant message
- **WHEN** five `agent_message_chunk` notifications with the same `messageId` arrive
- **THEN** the last turn holds one assistant message whose text is the concatenation of the five chunks

#### Scenario: Tool call update replaces the tool state
- **WHEN** a `tool_call` with status `in_progress` is followed by a `tool_call_update` with the same `toolCallId` and status `completed`
- **THEN** the view holds one tool call with that id, status `completed` and the updated output

#### Scenario: Update for another session is ignored
- **WHEN** a notification whose `sessionId` differs from the view's session arrives
- **THEN** the view is unchanged and the change report lists the notification as ignored

### Requirement: Standard ACP context compaction
Context compaction SHALL be read from the standard ACP `compaction_update` and `compaction_summary_chunk` session updates (client capability `session.compaction`, `CompactionCapabilities`), following the ACP contract: ID-addressed upsert, position fixed by the first update, patch semantics for `summary`, `error` and `_meta`, chunks appended in receive order. A compaction whose status is completed, failed or cancelled SHALL NOT return to in progress; later patches to its other fields still apply.

#### Scenario: First compaction update fixes the timeline position
- **WHEN** a `compaction_update` with a new `compactionId` and status `in_progress` arrives after turn 3, and a later update with the same id and status `completed` arrives after turn 5 has started
- **THEN** the view holds one compaction boundary after turn 3, with status `completed`

#### Scenario: Summary chunks append and create a compaction
- **WHEN** two `compaction_summary_chunk` updates for a first-seen `compactionId` arrive
- **THEN** the view holds one in-progress compaction whose summary is the two content blocks in receive order

#### Scenario: Compaction patch semantics
- **WHEN** a `compaction_update` omits `summary`, then another sets `error` to `null`, then another sets `summary` to `[]`
- **THEN** the first keeps the stored summary, the second clears the error, and the third clears the summary

#### Scenario: Unknown compaction status is not completed
- **WHEN** a `compaction_update` carries status `_vendor_paused`
- **THEN** the compaction is kept with an other status and is not shown as completed

#### Scenario: Settled compaction is not reopened
- **WHEN** a compaction with status `completed` receives a `compaction_update` with status `in_progress` and a new `summary`
- **THEN** the compaction keeps status `completed` and takes the new summary

#### Scenario: Terminal summary replaces streamed chunks
- **WHEN** three `compaction_summary_chunk` updates are followed by a `completed` `compaction_update` whose `summary` is one block with the whole text
- **THEN** the compaction's summary is that one block, equal to the summary a load snapshot of the same session holds

### Requirement: Snapshot and live stream equivalence
Hydrating a snapshot SHALL produce the same turns as applying the session's live stream (ACP session updates and state updates as the agent sends them live, including streamed deltas and structured prompt blocks), and the same turns as applying the agent's history replay, ignoring arrival timestamps.

#### Scenario: Snapshot and live stream produce the same turns
- **WHEN** one generated session is applied once as a load snapshot and once as its live stream
- **THEN** both views have equal turns with equal ids, entries, tool calls, compactions (summary content included), plan (plan id included), context usage, token breakdown and cost
- **AND** the snapshot view's run state equals the live view's run state after the last update

#### Scenario: Delegations agree live and after a load
- **WHEN** a generated session with one completed and one failed delegation is applied once as its live stream, with the subagents capability, and once as a load snapshot
- **THEN** both views hold the same subagents with the same state and stage, and each delegate tool call is linked to the same child session

#### Scenario: Snapshot and replay produce the same turns
- **WHEN** the same session is applied once as a load snapshot and once as the agent's history replay before a load response without a snapshot
- **THEN** both views have equal turns, tool calls, compactions and plan

### Requirement: Load during a run
A view built from a load taken during a run, followed by the updates the agent sends after that load, SHALL equal the view built from the whole live stream.

#### Scenario: Load during a run continues seamlessly
- **WHEN** a session is loaded while an assistant message is streaming, and the updates the agent sends after the load are applied
- **THEN** the view equals the view of a client that received the whole live stream, and the assistant message's text appears once and in full

### Requirement: Chunking invariance
Splitting the same text into different chunk sizes SHALL produce the same view.

#### Scenario: Chunk size does not change the view
- **WHEN** the same assistant text is streamed once in 1-character chunks and once in 64-character chunks
- **THEN** both views are equal

### Requirement: Change reports
Every applied batch SHALL return a change report that lists the ids of added, updated and removed turns, whether the session header changed, and any ignored or rejected inputs. Turns not listed SHALL be unchanged. Turn ids SHALL stay stable for the life of the view. After a load rebuilds the view, a turn with the same id and equal content as before SHALL keep its revisions and SHALL NOT be reported, unless its times changed.

#### Scenario: Streaming chunk reports only the last turn
- **WHEN** an `agent_message_chunk` extends the last turn of a 500-turn view
- **THEN** the change report lists exactly that turn as updated and no other turn

#### Scenario: Unchanged turns keep their content and id
- **WHEN** a tool call update for the last turn is applied
- **THEN** every other turn has the same id and equal content before and after the update

### Requirement: Turn entries with stable identity
Each turn SHALL hold its content as ordered entries (user message, assistant message, reasoning part, tool call, compaction boundary). Each entry SHALL have an id that is stable for the life of the view and a revision that grows whenever that entry changes. A turn's revision SHALL grow whenever any of its entries changes.

#### Scenario: Streaming chunk changes one entry
- **WHEN** an `agent_message_chunk` extends the assistant message of a turn that also holds 3 tool calls
- **THEN** only the assistant message entry gets a new revision, the 3 tool call entries keep their ids and revisions, and the turn's revision grows

### Requirement: Identity from the agent
Entries SHALL be keyed by entity type together with the agent's id for that entity (message id, tool call id, compaction id), as ACP keys entities, and turns by run id. Turn and entry ids SHALL NOT come from client-made ids, so the same session has the same ids live and after a reload.

#### Scenario: Reload keeps turn and entry ids
- **WHEN** a session watched live, including a prompt sent optimistically by this client, is loaded again from a snapshot
- **THEN** every turn and entry has the same id as before, and the change report lists no turn whose content is unchanged

#### Scenario: Same id on different entity types
- **WHEN** an agent message and an agent thought arrive with the same `messageId`
- **THEN** the view holds two entries, one assistant message and one reasoning entry

### Requirement: Older history pages
An older-history page SHALL be applied from the agent's raw older-history response, including its structured user prompts and truncation entries. It SHALL be merged in front of the existing turns by history position. Events already in the view SHALL NOT be duplicated, and the streaming turn, optimistic prompts and live updates received since the load SHALL be kept.

#### Scenario: Older page is prepended
- **WHEN** an older-history page with 10 turns is applied to a view loaded from a window
- **THEN** the 10 turns come before the existing turns and the change report lists only them as added
- **AND** the history paging state takes the page's `before` token or reports no older history

#### Scenario: Prepending during a streaming turn keeps live state
- **WHEN** an older-history page is applied while the last turn is still receiving chunks
- **THEN** the last turn keeps all chunks received so far and later chunks keep merging into it

#### Scenario: Overlapping page events are not duplicated
- **WHEN** a page contains events that the view already holds
- **THEN** each event appears once in the view

#### Scenario: Older page restores prompt attachments
- **WHEN** an older-history page carries a structured user prompt with a text block and an image block
- **THEN** that turn's user message holds the text and the image attachment

### Requirement: Optimistic prompts
A prompt submitted by the client SHALL appear at once as a pending prompt after the last turn, identified by its client prompt id. When the agent's user message for it arrives (matched by the client prompt id it carries, or by the message id the prompt response names), the pending prompt SHALL be removed and the agent's user message SHALL stand for it in its run's turn. A prompt SHALL NOT be matched by content or arrival order.

#### Scenario: Agent echo replaces the optimistic prompt
- **WHEN** an optimistic prompt is followed by a `user_message_chunk` carrying the same client prompt id, a message id and a run id
- **THEN** the view holds one user message for that prompt, in the run's turn and with an id from the agent's message id, and no pending prompt

#### Scenario: Prompt response links the prompt
- **WHEN** an optimistic prompt's user message arrived without a client prompt id, and the prompt then completes with a response naming that message id
- **THEN** the pending prompt is removed and the agent's user message stands for it

### Requirement: Client-local prompts
A prompt reported as failed SHALL stay as a failed prompt. Pending and failed prompts are client-local and SHALL survive a load.

#### Scenario: Failed prompt is marked failed
- **WHEN** an optimistic prompt is reported as failed with a message
- **THEN** the prompt is marked failed with that message and no agent reply is attached to it

#### Scenario: Snapshot keeps client-local prompts
- **WHEN** a load response with a snapshot is applied while the view holds one pending and one failed prompt that the snapshot does not contain
- **THEN** the view still holds both prompts with their status, after the snapshot's turns

### Requirement: Replayed updates applied once
Notifications that the client marks as replayed (for example, buffered updates drained after a webview reattach) SHALL be ignored when an identical notification was already applied live in the same view. Live notifications SHALL always be applied.

#### Scenario: Drained duplicate is ignored
- **WHEN** a live tool call update is applied and the same notification arrives again marked as replayed
- **THEN** the view is unchanged and the change report counts one duplicate

#### Scenario: Repeated live chunk text is kept
- **WHEN** two live chunks with identical text and message id arrive
- **THEN** the message text contains the text twice

### Requirement: Run state
The view SHALL report the session's run state (idle, submitting, thinking, streaming, tool running, waiting for the user, cancelled or failed), the running run's id, the active tool call, the last stop reason and the last error. Whether a run is active SHALL come from the agent's state updates (`running`, `requires_action`, `idle` with its stop reason), for any run. Session updates SHALL only refine an active run (thinking, streaming, tool running).

#### Scenario: State update starts and ends a run
- **WHEN** a state update reports run `r1` running, then a state update reports idle with stop reason `end_turn`
- **THEN** the run state is active with run id `r1`, then idle with last stop reason `end_turn`

#### Scenario: Run started elsewhere is shown
- **WHEN** a state update reports a run running that this client did not prompt
- **THEN** the run state is active with that run's id

#### Scenario: Waiting for the user
- **WHEN** a state update reports `requires_action` during a run
- **THEN** the run state is waiting for the user, and a later `running` returns it to an active state

#### Scenario: Running tool sets tool-running state
- **WHEN** a `tool_call` with status `in_progress` arrives during a run
- **THEN** the run state is tool running and the active tool call is that tool

### Requirement: Run state without state updates
When the agent sends no state updates, prompt outcomes and runtime observations SHALL decide whether a run is active. A runtime observation SHALL count any non-idle phase as an active run.

#### Scenario: Completed prompt returns to idle
- **WHEN** the agent sends no state updates and the client reports the prompt completed with stop reason `end_turn`
- **THEN** the run state is idle and the last stop reason is `end_turn`

#### Scenario: Busy runtime observation is an active run
- **WHEN** a runtime observation reports phase tools, waiting or closing on an idle view
- **THEN** the run state is active

#### Scenario: Idle runtime observation ends a stale run
- **WHEN** a runtime observation reports the session idle while the view still shows a run
- **THEN** the run state becomes idle and tools still marked running are no longer reported as active

### Requirement: Usage and cost
The view SHALL report context usage, the token breakdown (latest request and session totals, with a partial flag) and cumulative cost from `usage_update` notifications and from the snapshot's accounting and whole-session summary, whether or not the load was windowed, keeping the most recent authoritative value. Cost SHALL be taken only from accounting data, never summed from individual requests. Accounting that covers no model call SHALL give no cost.

#### Scenario: Usage update replaces context usage
- **WHEN** a `usage_update` with `used = 12000` and `size = 200000` arrives
- **THEN** the view reports 12000 of 200000 context tokens used

#### Scenario: Snapshot accounting sets cost
- **WHEN** a snapshot with session accounting of 0.42 USD complete is applied
- **THEN** the view reports a cost of 0.42 USD marked complete

#### Scenario: Usage update carries the token breakdown
- **WHEN** a `usage_update` carries `_meta.querymt.usage` with latest-request and session-total tokens marked partial
- **THEN** the view reports both token breakdowns and marks the totals as approximate

#### Scenario: Session without model calls has no cost
- **WHEN** a snapshot whose session accounting has no attempts and no generations is applied
- **THEN** the view reports no cost, as it does live where no accounting arrives

#### Scenario: Unwindowed snapshot reports context
- **WHEN** a snapshot of a load without a window carries a whole-session summary with context tokens and the model's context limit
- **THEN** the view reports that context usage

### Requirement: Active time
The view SHALL report the session's active time: the total time of its ended runs, and the start of the run that is active now, if any. After a load both SHALL come from the snapshot (summary and runtime status); live, each run's time from `running` to `idle` SHALL be added when it ends. Live and after a reload, the total SHALL agree to within one second per run.

#### Scenario: Reload keeps the total
- **WHEN** a session whose summary carries `activeMs` 120000 is loaded with no run active
- **THEN** the view reports 120000 ms of active time and no active run start

#### Scenario: Live run adds its time
- **WHEN** a view reporting 120000 ms receives `running` with `atMs` 10000 and `idle` with `atMs` 15000
- **THEN** it reports an active run start of 10000 ms while running, and 125000 ms with no active run start after `idle`

#### Scenario: Load during a run
- **WHEN** a snapshot with summary `activeMs` 120000 is loaded while its runtime status reports a run started at 50000 ms
- **THEN** the view reports 120000 ms of active time and an active run start of 50000 ms

### Requirement: One start per run
A run's start SHALL be set when the run begins and kept by every later `running` or `requires_action` for the same run, including a start restored from a snapshot. An `idle` for a run other than the active one SHALL be ignored.

#### Scenario: Permission wait keeps the run start
- **WHEN** a view receives `running` (`atMs` 10000), `requires_action`, `running` again for the same run (`atMs` 12000) and `idle` (`atMs` 20000)
- **THEN** it reports an active run start of 10000 ms throughout, and adds 10000 ms after `idle`

#### Scenario: Load during a run keeps the snapshot's start
- **WHEN** a snapshot reports a run started at 50000 ms and the current-state sync `running` for the same run follows without `atMs`
- **THEN** the view's active run start stays 50000 ms

### Requirement: Active time on the host's clock
Both ends of a run SHALL be measured on the host's clock (`atMs` of the state updates, the snapshot's run start), never one on the host's and one on the client's, and the added time SHALL NOT be negative.

#### Scenario: Client clock skew
- **WHEN** a snapshot reports a run started at 50000 ms (host time), the client's clock is 10 minutes behind, and `idle` arrives with `atMs` 65000 and client `at_ms` 5000
- **THEN** the view adds 15000 ms to the total
- **AND** an `idle` without `atMs` for that run clears the start and adds nothing

### Requirement: Older history leaves active time unchanged
Applying an older-history page SHALL NOT change the session's active time.

#### Scenario: Older history does not change active time
- **WHEN** an older-history page is applied
- **THEN** the view's active time is unchanged

### Requirement: Times of runs and messages
The view SHALL offer, in milliseconds on the host's clock, when each run started and ended and whether it was cancelled, when the host accepted, read or started each message that waited as steering or queued input, and when it stored every other message. The prompt that starts a run SHALL have the run's start. These times SHALL come from the timestamps and acceptance times of journal events, from a load summary's pending inputs, and live from the `atMs` of state updates only. A run's start SHALL be the first the view hears of the run, never a later `running` after a wait. Inputs and runs SHALL be joined by id, so the result does not depend on how the history was paged. A time the host did not say SHALL be absent, never taken from the client's clock or estimated; the end of an interrupted run is absent. The times are not part of the serialized view.

#### Scenario: Runtime change before the start
- **WHEN** a runtime status names a new active run and the run's first `running` update follows with `atMs` 14:30:10
- **THEN** the run and its prompt have the time 14:30:10

#### Scenario: Live stream, then a load
- **WHEN** a live session with a steered message is loaded again
- **THEN** the run's times are unchanged, the message has its acceptance and reading time only after the load, and the turn is reported as updated with its revisions kept

#### Scenario: Acceptance on an older page
- **WHEN** the newest page holds the run a queued message started and an older page holds its acceptance
- **THEN** after the older page the message has both times and its turn is reported as updated

#### Scenario: Interrupted run
- **WHEN** the agent closes a run as `interrupted` a day after it stopped
- **THEN** the run has a start and no end

### Requirement: Accounting detail
The view SHALL hold the session's latest accounting snapshot as the agent sends it (billing scope, known subtotal, complete total, completeness reasons, attempt counts and the active cycle's budget), taken from the load snapshot and from `_meta.querymt.accounting` on usage and session info updates, so a client can explain a cost and not only show it. The cost SHALL be derived from that snapshot. Accounting that covers no model call SHALL leave the snapshot empty, as live.

#### Scenario: Subscription-only accounting
- **WHEN** a snapshot whose session accounting has only excluded attempts is applied
- **THEN** the view holds that accounting with billing scope excluded, and reports no dollar amount as complete

#### Scenario: Live accounting replaces the snapshot's
- **WHEN** a `usage_update` carries newer accounting in `_meta.querymt.accounting` after a load
- **THEN** the view holds the newer accounting and the cost derived from it

#### Scenario: Budget is kept
- **WHEN** accounting with an active cycle and budget arrives
- **THEN** the view holds the cycle's budget subtotal, completeness and best-effort flag

### Requirement: Compaction token counts in the view
A compaction entry SHALL expose the tokens before and after the compaction from `_meta.querymt.compaction`, and SHALL hold the same counts live, after a replay and after a load snapshot.

#### Scenario: Compaction counts after a reload
- **WHEN** a compaction is watched live and the session is then loaded from a snapshot
- **THEN** both views hold the same tokens before and after for that compaction

### Requirement: No stale context after a model change
A context measurement taken before the session's current model was selected SHALL NOT be reported as the session's context usage. The view SHALL report no context usage from a model change until a measurement for the new model arrives, live and after a load.

#### Scenario: Model change hides stale context live
- **WHEN** a `usage_update` reports context usage, then the agent reports that the context measurement no longer applies because the model changed
- **THEN** the view reports no context usage until the next `usage_update`

#### Scenario: Snapshot ignores a measurement older than the model
- **WHEN** a snapshot's summary holds a context measurement taken before its current model was selected
- **THEN** the view reports no context usage, as a live view of the same session does

#### Scenario: Measurement after the model change is kept
- **WHEN** a snapshot's summary holds a context measurement taken after its current model was selected
- **THEN** the view reports that measurement against the new model's context limit

### Requirement: Plans and reasoning parts
The view SHALL hold the session's current plan, replaced by `plan` and `plan_update` and cleared by `plan_removed`. Reasoning SHALL be kept as separate parts when updates carry a reasoning part id (`_meta.querymt.reasoning_part_id`); chunks of the same part SHALL merge.

#### Scenario: Plan update replaces and plan removal clears
- **WHEN** a `plan_update` with 3 entries arrives, then a `plan_update` with 2 entries, then a `plan_removed` for the same plan
- **THEN** the view's plan has 3 entries, then the 2 new entries, then no plan

#### Scenario: Todo plan keeps its id after a reload
- **WHEN** a session whose todo list the agent sent live as a `plan_update` is loaded from a snapshot
- **THEN** the view's plan has the same plan id and entries as the live view

#### Scenario: Reasoning parts stay separate
- **WHEN** `agent_thought_chunk` updates for one message arrive with reasoning part ids `p0`, `p0`, `p1`
- **THEN** that message holds two reasoning parts, `p0` with both of its chunks and `p1` with one

### Requirement: Session configuration, undo, inputs and subagents
The view SHALL hold the current config options, the undo stack and last undo result, pending queued and steered inputs, and the session's subagents, each updated by its matching event and merged by id. Subagents SHALL come from ACP `subagent_update` updates (an upsert per child session id) and from the snapshot's `subagentUpdates`. A tool call whose content references a child session SHALL be linked to that subagent.

#### Scenario: Config option update merges by id
- **WHEN** a `config_option_update` carries only the model option
- **THEN** the model option is replaced and the other options keep their values

#### Scenario: Input state notification updates a pending input
- **WHEN** an input-state notification moves a queued input to started
- **THEN** that input is no longer pending and the others are unchanged

#### Scenario: Undo stack is replaced
- **WHEN** an undo stack with two frames, one with a failed restore, is applied
- **THEN** the view lists both frames in order and marks the failed one

#### Scenario: Subagent update patches the child
- **WHEN** a `subagent_update` announces a child session as running, then another for the same child reports it idle
- **THEN** the view holds one subagent for that child, with state idle and the fields of the first update that the second did not change

#### Scenario: Tool call links a child session
- **WHEN** a `tool_call_update` carries content that references a child session announced by `subagent_update`
- **THEN** that tool call is linked to the child's subagent

#### Scenario: Snapshot restores subagents
- **WHEN** a snapshot whose `subagentUpdates` lists two children is applied
- **THEN** the view holds both subagents with their latest state

### Requirement: Session cursors
The view SHALL hold the session cursors the agent announces with ACP `cursor_update`, keyed by cursor id, each with its anchor and capabilities. The first anchor received for a cursor SHALL be kept; later updates SHALL only patch its capabilities. A cursor whose anchored entity is not in the view SHALL be kept but reported as unplaced, never placed by guess.

#### Scenario: Cursor is placed at its anchor
- **WHEN** a `cursor_update` with a fork capability is anchored after an agent message the view holds
- **THEN** the view lists the cursor with the fork capability, placed after that message's entry

#### Scenario: Capabilities are patched, the anchor is kept
- **WHEN** a later `cursor_update` for the same cursor clears its capabilities and names a different anchor
- **THEN** the cursor keeps its first anchor and has no capabilities

#### Scenario: Cursor without its entity is unplaced
- **WHEN** a `cursor_update` is anchored to a message the view does not hold
- **THEN** the cursor is listed as unplaced

### Requirement: Cursors across loads
A load SHALL discard the cursors held for the session and rebuild them from the cursors it carries. An older-history page SHALL add its cursors to the ones held.

#### Scenario: Load rebuilds cursors
- **WHEN** a view holding three cursors applies a load whose snapshot carries one cursor
- **THEN** the view holds only that one cursor

### Requirement: Truncated tool content
Tool arguments or results marked as truncated in a windowed snapshot SHALL be reported as truncated with their full size. Full content supplied later by the client SHALL replace the truncated value.

#### Scenario: Truncated result is marked
- **WHEN** a snapshot marks a tool result as truncated with a full size of 400000 bytes
- **THEN** that tool call reports a truncated result and 400000 full bytes

#### Scenario: Full content replaces the prefix
- **WHEN** the client supplies the full result for that tool call
- **THEN** the tool call reports the full result and is no longer truncated, and only its turn is reported as updated

### Requirement: Deterministic output
The same sequence of inputs SHALL produce the same view and change reports, byte for byte when serialized. Times in the view SHALL come only from inputs.

#### Scenario: Repeated reduction is identical
- **WHEN** one recorded input sequence is applied twice to new views
- **THEN** the serialized views and change reports are identical

### Requirement: Tolerant input handling
Unknown session update kinds and unknown agent event kinds SHALL be skipped and counted in the change report. A malformed input SHALL be rejected with an error in the change report and SHALL NOT change the view. Inside a snapshot or an older-history page, decoding SHALL be per event: an event that fails to decode SHALL be skipped and reported with its history position, and the other events SHALL be applied. No input SHALL abort the reducer.

#### Scenario: Unknown update kind is skipped
- **WHEN** a notification with an unknown `sessionUpdate` value arrives
- **THEN** the view is unchanged and the change report counts one unknown input

#### Scenario: Malformed input is rejected
- **WHEN** a batch contains a notification whose `update` is not an object, followed by a valid chunk
- **THEN** the change report holds an error for the first input and the valid chunk is applied

#### Scenario: Bad event inside a snapshot is skipped
- **WHEN** a snapshot of 200 events contains one event of a known kind whose fields fail to decode
- **THEN** the other 199 events are applied and the change report holds one error naming that event's history position

### Requirement: Bounded debug event log
The view SHALL keep a debug log of applied inputs (kind, short summary, message id) limited to the newest 1,000 entries, with a count of dropped entries.

#### Scenario: Debug log keeps the newest entries
- **WHEN** 1,500 inputs are applied
- **THEN** the debug log holds the newest 1,000 entries and reports 500 dropped

### Requirement: Native Rust library
The session view reducer SHALL be usable as a native Rust library by clients outside the QueryMT workspace. Its dependency tree SHALL contain no async runtime, no database driver and no workspace-internal helper crate, and a view SHALL be movable between threads.

#### Scenario: Out-of-workspace client builds
- **WHEN** a crate outside the workspace depends on the reducer through a path dependency
- **THEN** it builds natively and for `wasm32-unknown-unknown`, and its dependency tree contains no tokio, rusqlite or `querymt-workspace-hack`

#### Scenario: Snapshot hydrated on a background thread
- **WHEN** a native client applies a large snapshot to a view on a background thread and then moves the view to its UI thread
- **THEN** the view on the UI thread equals a view that applied the same snapshot on the UI thread

### Requirement: Borrowed reads for native clients
A native client SHALL be able to read the turn order, a turn and its entries, and a single entry by id without copying entry content. Reading SHALL NOT change the view.

#### Scenario: Reading a turn copies no content
- **WHEN** a native client reads the last turn after each of 100 streamed chunks while that turn holds a 400 KB tool result
- **THEN** the reads allocate no copy of the tool result or the message text

#### Scenario: Borrowed and owned reads agree
- **WHEN** a turn is read by reference and through the owned accessor
- **THEN** both have the same id, revision and entries

### Requirement: Command descriptors in the view
Each command of the session's command list SHALL expose the descriptor the agent advertised for it: source, effect, input need and accepted submissions. A field the agent did not send, or sent with a value the view does not know, SHALL be exposed as absent; the command SHALL still be listed.

#### Scenario: Descriptor is read from the catalog
- **WHEN** an `available_commands_update` entry `compact` carries `_meta.querymt` with `source` `builtin`, `effect` `action`, `input` `optional` and `accepts` `["prompt", "queue"]`
- **THEN** the view's `compact` command exposes those four values

#### Scenario: Catalog without descriptors
- **WHEN** an `available_commands_update` from an agent that sends no `_meta.querymt` is applied
- **THEN** every command is listed with its name, description and input hint, and its four descriptor fields are absent

#### Scenario: Unknown descriptor value is absent
- **WHEN** a catalog entry carries `effect` `workflow` and `source` `project`
- **THEN** the command is listed with source `project` and no effect

### Requirement: Invocation records on entries
A user message or a compaction whose update carried `_meta.querymt.slashCommand` SHALL expose that record: name, arguments, source, effect and client prompt id. Once set, a record SHALL stay on its entry when later updates for the same entry do not repeat it. An entry built from a load snapshot SHALL expose the same record as the one built from live updates.

#### Scenario: User message exposes its record
- **WHEN** a `user_message_chunk` carries `slashCommand` with `name` `explain` and `arguments` `closures`
- **THEN** the view's user message exposes that record and keeps the chunk's content as its blocks

#### Scenario: Compaction keeps its record through later updates
- **WHEN** an `in_progress` `compaction_update` carries a `slashCommand` and the `completed` update for the same id carries none
- **THEN** the completed compaction still exposes the record

#### Scenario: Loaded prompt command exposes its record
- **WHEN** a load snapshot holds a `prompt_received` event with `slash_command` `explain` and the prompt record of that message
- **THEN** the view's user message has the prompt record's blocks and exposes the record

### Requirement: Command replies are their own entries
An `agent_message_chunk` that carries `_meta.querymt.slashCommand` SHALL become a command reply entry holding the record, the text and the error code from `_meta.querymt.slashCommandError` when present. A command reply SHALL NOT be merged into an assistant message, and an assistant chunk SHALL NOT be merged into a command reply. Chunks that carry the same message id SHALL form one command reply. A chunk without a message id SHALL start a new command reply.

#### Scenario: Command reply is not an assistant message
- **WHEN** an `agent_message_chunk` with text `[]` carries `slashCommand` `worktree` with `arguments` `list`
- **THEN** the view holds a command reply entry with that record and text, and no assistant message for it

#### Scenario: Command reply does not join the preceding assistant message
- **WHEN** an assistant chunk without a message id is followed by an `agent_message_chunk` without a message id that carries a `slashCommand`
- **THEN** the view holds one assistant message and one command reply, in that order

#### Scenario: Command reply exposes its error code
- **WHEN** an `agent_message_chunk` carries a `slashCommand` and `slashCommandError` `owner_active`
- **THEN** the command reply exposes error code `owner_active`

#### Scenario: Command replies without a message id stay apart
- **WHEN** two `agent_message_chunk` updates without a message id arrive, each carrying a `slashCommand` `worktree` with `arguments` `list`
- **THEN** the view holds two command replies, each with the text of its own chunk

#### Scenario: Agent message without a record stays an assistant message
- **WHEN** an `agent_message_chunk` carries `_meta.querymt.worktreeCommand` and no `slashCommand`
- **THEN** the view holds an assistant message for it

### Requirement: A record replaces the optimistic prompt it answers
When an entry's record first names a client prompt id, the pending prompt with that id SHALL be removed and the entry SHALL stand for it. For a command reply that is when it is added; for a compaction it is the first update that carries the record. The prompt's completion SHALL still end its submission: when no run started for it, the run state SHALL return to idle.

#### Scenario: Command reply replaces the pending prompt
- **WHEN** an optimistic prompt `c1` is followed by an `agent_message_chunk` whose `slashCommand.clientPromptId` is `c1`
- **THEN** the view holds the command reply and no pending prompt

#### Scenario: Manual compaction replaces the pending prompt
- **WHEN** an optimistic prompt `c1` is followed by a `compaction_update` whose `slashCommand.clientPromptId` is `c1`
- **THEN** the view holds the compaction and no pending prompt

#### Scenario: Compaction that receives its record later replaces the pending prompt
- **WHEN** an optimistic prompt `c1` is followed by a compaction summary chunk for compaction `k1`, then by a `compaction_update` for `k1` whose `slashCommand.clientPromptId` is `c1`
- **THEN** the view holds one compaction with that record and no pending prompt

#### Scenario: Run state returns to idle after a command answered without a run
- **WHEN** the agent's state updates were seen for an earlier run, then an optimistic prompt `c1` is followed by a command reply for `c1` and a prompt completion for `c1` that names no message
- **THEN** the run state is idle and the view holds no pending prompt

### Requirement: Command replies outside a run form their own turn
A command reply that carries no run id while no run is running SHALL start a new turn after the last turn. A command reply that arrives while a run is running SHALL join that run's turn, like other content without a run id.

#### Scenario: Command reply outside a run starts a turn
- **WHEN** a view with two finished turns receives a command reply with no run id
- **THEN** the view holds a third turn whose only entry is the command reply

#### Scenario: Command reply during a run joins the running turn
- **WHEN** the session reports run `r1` running and a command reply with no run id arrives
- **THEN** the command reply is an entry of `r1`'s turn

### Requirement: Pending delegation stage on tool calls
A tool call SHALL hold the delegation stage carried in `_meta.querymt.delegation.stage` of its `tool_call_update`s, live and from a snapshot's `delegateToolCallUpdates`. The stage SHALL be cleared when the tool call is linked to a child session, reported `failed`, or given `_meta.querymt.delegation.stage` `null`. A stage that arrives after the tool call is linked to a child SHALL be ignored. Updates without that `_meta` SHALL leave the stage unchanged.

#### Scenario: Tool call holds a queued stage
- **WHEN** a `tool_call_update` for delegate tool call `t2` carries `_meta.querymt.delegation.stage` `queued`
- **THEN** the view's tool call `t2` holds delegation stage `queued`

#### Scenario: Linking a child clears the stage
- **WHEN** tool call `t2` holds stage `executing` and a `tool_call_update` then gives it `session` content referencing child `c2`
- **THEN** tool call `t2` is linked to `c2` and holds no delegation stage

#### Scenario: Failed delegate call clears the stage
- **WHEN** tool call `t2` holds stage `queued` and is then reported `failed`
- **THEN** tool call `t2` holds no delegation stage

#### Scenario: Delegation ended without a child clears the stage
- **WHEN** tool call `t2` holds stage `queued` and a `tool_call_update` then carries `_meta.querymt.delegation.stage` `null`
- **THEN** tool call `t2` holds no delegation stage and keeps its status

#### Scenario: Snapshot restores a queued stage
- **WHEN** a snapshot whose `delegateToolCallUpdates` holds stage `queued` for tool call `t2` is applied
- **THEN** the view's tool call `t2` holds delegation stage `queued`

#### Scenario: Pending stage agrees live and after a load
- **WHEN** a generated session with one queued delegation is applied once as its live stream, with the subagents capability, and once as a load snapshot
- **THEN** both views hold the same delegation stage on that delegate tool call

#### Scenario: Cancelled queued delegation agrees live and after a load
- **WHEN** a generated session whose queued delegation is then cancelled before it gets a slot is applied once as its live stream, with the subagents capability, and once as a load snapshot
- **THEN** neither view holds a delegation stage on that delegate tool call

### Requirement: Delegation links survive older history pages
Child-session links from a snapshot's summary and pending delegation stages from its `delegateToolCallUpdates` SHALL be kept for delegate tool calls the loaded window does not contain, and SHALL be applied when an older-history page brings those tool calls into the view.

#### Scenario: Older page links a delegate tool call
- **WHEN** a windowed snapshot's summary links tool call `t1` to child `c1`, `t1` is not in the window, and an older-history page containing `t1` is then applied
- **THEN** tool call `t1` in the view is linked to `c1`

#### Scenario: Older page restores a pending stage
- **WHEN** a windowed snapshot's `delegateToolCallUpdates` holds stage `queued` for tool call `t2`, `t2` is not in the window, and an older-history page containing `t2` is then applied
- **THEN** tool call `t2` in the view holds delegation stage `queued`

### Requirement: Live delegation updates for tool calls outside the view
A live `tool_call_update` that carries nothing but `_meta.querymt.delegation` and/or `session` content, for a tool call the view does not hold, SHALL NOT add a tool call to the view. Its stage or child link SHALL be kept, replacing what a snapshot kept for that tool call (a `null` stage drops the kept stage), and SHALL be applied when the tool call enters the view, from an older-history page or a later `tool_call`.

#### Scenario: Live stage for a tool call outside the window
- **WHEN** a windowed snapshot holds stage `queued` for tool call `t2` outside its window, a live `tool_call_update` then carries stage `executing` for `t2`, and an older-history page containing `t2` is then applied
- **THEN** the view gained no tool call from the live update
- **AND** after the page, the view holds exactly one tool call `t2`, with delegation stage `executing`

#### Scenario: Live child link for a tool call outside the window
- **WHEN** tool call `t1` is outside a windowed snapshot's window, a live `tool_call_update` then gives `t1` `session` content referencing child `c1`, and an older-history page containing `t1` is then applied
- **THEN** the view gained no tool call from the live update
- **AND** after the page, the view holds exactly one tool call `t1`, linked to `c1` and with no delegation stage
