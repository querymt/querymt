---
id: gpui-sessions
title: Open sessions, the session core and the transcript projection
description: How a conversation is held open (OpenSession, SessionKey, the store's weak hub), how agent inputs reach SessionCore and are projected into transcript Items, batching, background hydration, the single prompt path and steer/queue delivery.
tags: session, open session, transcript, projection, reducer, session core, overlay, prompt, steer, queue, flush, hydration, lifetime, undo, fork, remote, detached, reconnect, remoteAttachment, attachSession
knowledge_paths: ["crates/querymt-gpui/src/session.rs", "crates/querymt-gpui/src/session/*.rs", "crates/querymt-gpui/src/ui/session_pane.rs"]
knowledge_sources: ["crates/querymt-gpui/src/session/open.rs", "crates/querymt-gpui/src/session/view.rs", "crates/querymt-gpui/src/session/projection.rs", "crates/querymt-gpui/src/session/overlay.rs", "crates/querymt-gpui/src/store/hub.rs#AgentsStore::open", "crates/querymt-gpui/src/store/mcp_session.rs#AgentsStore::after_load_mcp"]
---

# Open sessions, the session core and the transcript projection

Design decisions referenced here: `openspec/changes/use-agent-session-core/design.md`
(reducer, projection, overlay, batching: D1–D10) and
`openspec/changes/add-quick-session-panel/design.md` (open-session entities, events, panes:
D1–D6). The two overlap in numbers: `src/session/open.rs` cites D2–D4 of the quick-panel
change but D6 (flush, hydration) of `use-agent-session-core`, and `src/session/view.rs`
cites D9 of the archived slash-commands change. See the map in [README.md](README.md).

## Ownership: one entity per open session

- `SessionKey { agent: AgentId, session: SessionId }` identifies a session; `SessionRef { key,
  cwd, title }` is what a surface asks to open. The newtypes exist only at the open-session
  boundary; the rest of the store keeps `&str` (`src/session/open.rs`).
- `OpenSession` is a GPUI entity holding `key`, `view: SessionView`, a `Link` (the
  agent's `Rc<RpcClient>`, `connected`, `generation`, `SessionCaps`, which include
  `mcp_replace` and `session_tools`, read only by tests (the store decides from
  `AgentRuntime`), and `remote_attach` (`querymt/remote/attachSession`), which gates
  reconnecting a detached remote session, `tool_content` and `tool_image`
  (`querymt/session/toolContent`, `querymt/session/toolImage`; `request_tool_image` asks for
  the original of a tool's image and marks the call `ContentFetch::Loading("image")`) and an `McpSnapshot`: the session's attached MCP servers, the saved list,
  the agent's connectors, the secrets cache and whether the session is remote, which the
  store hands it at `adopt` and replaces with `set_mcp` whenever they change (see
  [mcp-servers.md](mcp-servers.md)). It also holds `mode_models` (mode id -> model selection
  key, in memory only: the model the session last had in each mode since it was opened;
  written by `leave_mode` with the intended model when the user leaves a mode, and by
  `set_option` when the agent confirms a model change, for the mode current at the
  confirmation unless a mode change is unconfirmed then; read through `mode_model`),
  `model_inflight` (the key of the model change sent) and `model_wanted`, a model change
  waiting for it (see "Options" below); `intended_model` is the waiting key, else the one
  in flight. Finally `reconnect` (`ReconnectState`) and `last_auto_reconnect` for a
  detached remote session (see "Detached remote sessions" below).
- `AgentsStore::open(SessionRef)` returns the live entity from the store's hub
  (`HashMap<SessionKey, WeakEntity<OpenSession>>`) or creates one and starts `session/load`.
  A session whose last load failed is reloaded when opened again, with the folder it is
  opened with then.
- **The folder** (`view.cwd`). A QueryMT agent refuses a load with another folder than the
  session's own (`conflicting_cwd`, for a session bound to a worktree) and takes an empty one
  as "where it runs". A delegate may have its own worktree and is not in the session list, so
  `SessionPane::open_child` uses only what the agent said (the list, the `cwd` of the
  `subagent_update`), else opens it with an empty folder; for an agent that is not QueryMT's an
  unset folder is the parent's (ACP). The load's answer then sets `view.cwd`
  (`launch::loaded_cwd`) and `OpenSession::worktree`, which the details panel shows for a
  session that is not listed. When the answer names no folder either (a delegate in its
  parent's checkout), `AgentsStore::look_up_folder` asks `querymt/session/lookup`.
- **Lifetime is the strong handles.** Surfaces (`SessionPane`, the quick panel's
  `QuickState`) hold `Entity<OpenSession>`; the store holds only weak ones. When the last
  surface drops its handle the session closes; the next input routed to it finds a dead
  weak entry and prunes it. There is no manual reference counting and no close call to the
  agent.
  A `SessionPane` keeps its own composer, chrome and transcript-item state in the groups
  `ComposerState`, `ChromeState` and `ItemsState` (see [ui.md](ui.md)); none of that is on
  the `OpenSession`, which two panes of the same session share.

## Calls go one way

GPUI panics on re-entrant entity updates, so:

- The store may call into an `OpenSession` (routing inputs, `rebind(link)` on
  connect/disconnect, `reload`).
- An `OpenSession` never reads or updates `AgentsStore`. It talks to the agent through its
  `Link`, and anything the store must do afterwards leaves as an `OpenSessionEvent`
  (`TurnFinished`, `Loaded { skipped_mcp, title }`, `Cancelled`, `Idle`, `McpLeftOut`,
  `ModeChanged { mode, before }`, `Undelivered { text, attachments }`), delivered after the update ends and handled in
  `AgentsStore::on_session_event`.
- That is also why the session carries an `McpSnapshot` instead of reading the saved servers:
  the store keeps it current. `Idle` is emitted by `note_run_state` when `view.running()`
  turns false (after a flush, a load, a prompt's start and end, a steer or queue answer);
  the store uses it, like `TurnFinished`, to send an MCP server change that waited for the
  turn to end (`pump_mcp`).

## From agent inputs to rows

- `querymt_agent_session_core::SessionCore` (`crates/agent-session-core`, a path
  dependency in the same workspace) is the **only writer** of conversation state. `SessionView` (struct in
  `src/session.rs`, methods in `src/session/view.rs`) wraps it with a projection
  (`src/session/projection.rs`) and an `Overlay` (`src/session/overlay.rs`).
- Agent notifications become `SessionInput`s (`queue_session_update`, `queue_state_update`,
  `queue_runtime`, `queue_input_state`) and are queued. `OpenSession::schedule_flush`
  applies the queue once after `SESSION_FLUSH_MS` (8 ms): a burst of streamed chunks is one
  batch, one `ChangeReport` and one `cx.notify()` on that session only. Prompt, history and
  load actions call `feed`, which flushes the queue first so order is kept.
- **Titles.** `SessionCore` uses `title_observed` to distinguish an unobserved title from an
  explicitly cleared one. A string or null in `session_info_update` or `session/load`'s
  `_meta.title` sets that state; omission leaves it alone, and history hydration preserves
  an observed title or clear. `SessionView` uses that state for its header. `OpenSession`
  strips a load's title if a newer patch was queued during the request. `Loaded` carries
  the accepted title and its optional activity time for the store to patch existing catalog
  rows; it omits that metadata if a title patch arrived during background hydration.
  A title is often a first prompt, cut by the agent, and nothing says whether it was typed:
  `util::title_line` makes it one line without Markdown where it is shown
  (`SessionSummary::display_title`, `SessionView::title`) and leaves ambiguous markers.
  `SessionSummary::title` and both `effective_title`s keep what the agent sent.
- The projection maps each turn to a contiguous slice of `items: Vec<Item>` and rebuilds
  only the turns the change report names, so unchanged rows keep their `key`, `rev` and
  `Arc<ToolCall>` (the row cache in `src/ui/session_view/transcript.rs` compares `ToolCall::uid`, which
  `next_call_uid` gives each build of a call and never reuses, unlike an `Arc` address; a
  call that changes is built again with a new `uid`).
  `Item.key` is the core entry id; consecutive reasoning and tool entries group into one
  `ItemKind::Work` keyed by its first entry.
- **Times.** The core keeps only what the agent said, on the agent's clock, joined by run and
  input id when it is read (`TurnRef::run_times`, `TurnRef::message_times`; rules in
  `crates/agent-session-core/src/store/times.rs`, behaviour in
  `openspec/specs/session-view-state`). Live that is a run's start and end (`stateUpdate.atMs`,
  the same seconds the journal stores); the prompt that starts a run has its start. The first
  word of a run decides its start, so a `running` after a wait is none, and `runtimeChanged`,
  which comes before it, does not count. When a text was stored and when a waiting message was
  accepted or read has no time in the live stream: it comes with the next load, or for an
  acceptance also with an older page.
- **Until then** the row shows when this device noticed it: `Overlay::seen`, by message or input
  id, filled by `update_input` (not while a load is open: an agent without snapshots replays
  the conversation then), `note_input_state` and `rekey_input` (the moment `send` added the
  input). `projection.rs` `message_times` prefers the agent's time and marks the other
  (`Stamp::seen`); no length is ever made from one. A load whose times alone differ reports the
  turn as updated with its revisions kept.
- **The end of a turn** is `TurnSlice::finished`: the run's end and length, named when it was
  cancelled; nothing for an interrupted run (the agent closes it when it opens the session
  again); in a fork, which copies messages without runs, when the answer was written. Live, the
  agent reports failed and interrupted runs like completed ones.
- A delegate tool call's `ToolCall.delegation_stage` is copied from the core's
  `ToolCallEntry.delegation_stage` (`build_tool_call`). The core sets it from a
  `tool_call_update` with `_meta.querymt.delegation.stage` (`queued` while the delegation
  waits for a slot, `executing` once it holds one) and clears it on `stage: null` or when the
  child session is linked. Agents that do not send it leave it `None`.
- **Agent-message header.** Agents that answer each other put flat YAML front matter
  (`type: agent_message`, IDs) before a reply. `ItemKind::Agent.text` always is what the agent
  sent; `body` is where the shown part starts and `Item::reply()` returns it (what the row,
  find, "Copy response" and the fork dialog use). `project_turn` sets `body` from the turn's
  entries, not from neighbouring rows: only the first non-blank assistant text after a tool
  call of the same turn can have a header. Reasoning alone does not count as a tool; reasoning
  or a compaction in between changes nothing; a user message (steering too) or a command reply
  ends the chance, the next tool call gives a new one. `util::reply_body` then wants the text
  to start with a complete header of at most 4 KiB: `type: agent_message` first, one
  `key: value` string per line, no key twice, `kind`, `from`, `to` and `message_id` present
  and not null (an unquoted `null`; `~` is refused for any key), and a body after it. Anything
  else, a header without a body included, is shown whole. The fields are display data: nothing
  acts on them.
  - "Copy response" and the fork preview trim each reply or their join, but not the
    indentation of the first line after a header (`Item::reply_start`).
  - A waiting message (`PendingInput`, sent from here or listed by the agent on a load) is a
    whole message, so the panel asks `util::reply_body` without the tool rule.
    `PendingInput.text` stays what was sent.
  - While the run streams and the reply is the last entry, a text that can still become a
    header is held back (`body == text.len()`, an empty row), so its closing `---` never
    flashes as a heading. `Cache::held` names that turn and `feed` rebuilds it with the next
    input, because the end of a run changes no turn. An unclosed header is then shown.
  - So `body` can change while `Item.rev` stays: whatever caches a reply by `rev` must
    compare `body` too (`RenderCtx::sig`, `find::stamp`).
  - A run too long for one history page can be cut between its tools and its reply. The core
    keeps the parts as two turns, so that reply keeps its header.
- Slash-command records (`UserMessage.slash_command`, `CompactionEntry.slash_command`,
  `CommandReply.slash_command`) are what the projection reads to tell a command from a
  prompt; it never inspects the text of a confirmed message. (The one exception is a prompt
  this client sent that is not confirmed yet; see "Command rows" below.) A user row with a record has `text` = `/name arguments` (what was typed) and
  `command: Some(UserCommand { name, expansion })`, where `expansion` is the prompt the model
  received (the UI shows it behind "Show prompt"). A compaction with a record has
  `Compaction.requested = Some(arguments)` (empty for no instructions); automatic compactions
  have `None`. Without records, rows look as before.
- **Command rows.** A command the agent runs itself (an `action` effect) has no prompt
  bubble and no assistant reply; it is one `ItemKind::Command { name, arguments, output,
  state: CommandState }` row (`name` without the slash, `arguments` the trimmed text after
  it). `CommandState` is `Running` (sent, not answered), `Done` or `Failed`. Two sources
  make one:
  - an `EntryKind::CommandReply` entry (the agent's reply, keyed by the entry id): `output`
    is the reply text, indented when it parses as a JSON object or array and as it is
    otherwise (a bare number or string included), and the state is `Failed` when the reply
    carries an error code, else `Done`;
  - a prompt this client sent that is still pending or failed (`pending_command_row`): when
    its text names a command in the session's advertised catalog
    (`header().available_commands`, matched by `commands::recognise`) whose
    `CommandTraits::is_action()` holds, the row is `Running` with no output, or `Failed`
    with the sending error. A command without a descriptor, or a prompt-effect command,
    stays a user bubble, and a `Sent` (confirmed) message is never recognised from its text.
    The catalog is the one known when the row is built.
  `project_turn` takes the catalog as a parameter for this. An agent reply the agent does
  not store is gone after a reload. A `/compact` is shown by its compaction divider, not by
  a command row, once the agent answers.
- The overlay holds client-only state the core leaves out: notices anchored to turn ids,
  load/history errors, modes, access, tool content fetches, steer/queue inputs the agent
  has not confirmed yet, and why a prompt sent here failed (`failures`, with the cards
  dismissed in `dismissed_failures`).
- **Background hydration.** A `session/load` response over `HYDRATE_BYTES` (256 KiB) is
  decoded on `cx.background_executor()` (native only; wasm hydrates inline). While it runs
  `flush` leaves the queue alone, so live inputs apply after the load, in order.
- **MCP servers on load.** When the snapshot has attached servers (`needs_build`),
  `load` first builds the request's `mcpServers` on the background executor (it reads the
  credential store), reports secrets it could not read with `McpLeftOut`, and then sends.
  Each load bumps `load_seq`; a load whose servers were still being built when a newer one
  started (a reload, a reconnect) sends nothing, and a load answered after a newer one
  started is dropped, both when its answer arrives and after its background hydration, so
  it never replaces the transcript or the skipped servers, clears `loading` or emits
  `Loaded`. A failed load's copyable report names the servers, never their settings.
  `Loaded` carries the response's skipped servers, after which the store reads the tool
  inventory and, when the session has attached servers, re-sends them once that read
  answers (`after_load_mcp`; see [mcp-servers.md](mcp-servers.md), the inventory gate).

## Sending

- `Delivery::{Prompt, Steer, Queue}` maps to `session/prompt`, `_querymt/session/steer`,
  `_querymt/session/queue` in one exhaustive `match`.
- `OpenSession::start_prompt` is the **one** place a turn starts (launch's first prompt
  and later sends): optimistic user row with a `client_prompt_id` (`gpui-<ms>-<n>`),
  `prompting = true`, `session/prompt` with `_meta.querymt.client_prompt_id`, then
  `finish_prompt` feeds `PromptCompleted`/`PromptFailed`, adds stop-reason notices,
  refreshes the undo stack and emits `TurnFinished`. A failure (other than a mesh usage
  limit, which the store explains with its own card) is read into a
  `failure::PromptFailure` from the error's `data` (kind, the provider's own message,
  provider, model, `retryable`; without data, from its words) and recorded in
  `Overlay::failures` by client prompt id *before* `PromptFailed`, so the failed prompt's
  row is `ItemKind::Failure` (one card: title by kind, the provider's words, the raw error
  behind Details, Retry, Dismiss, Copy, Copy with details) instead of a red notice; the core
  keeps the summary as the prompt's error. The projection finds the record by the entry's
  `client_prompt_id`: the agent's echo replaces the pending row without it, and the core's
  `prompt_failed` gives the failed entry its id back, so a prompt the provider refused
  after the echo (the usual case) has its card too. `retry_failed` sends the prompt's
  content again as it was (the agent has no retry of its own; it retries the provider
  before failing); without a connection it keeps the card and adds "The agent is not
  connected.". `dismiss_failure` hides the card, re-projecting only its turn. Failures are
  client-only: after a reload the prompt shows its plain note.
- **A run that ends on a limit** (`max_tokens`, `max_turn_requests`) says why, once: the agent's
  last `notice` warning of the run ("Stopped: Max steps (2) reached"), else a fixed text for
  the stop reason. `max_turn_requests` is a step limit, a turn limit or a blocked delegation, so
  its fixed text names none. `keep_warning` holds the warning; `finish_prompt` shows it, or
  `note_unprompted_stop` when the run ends (`stateUpdate` `idle`) without a prompt of this app
  (a queued message). Other notices (hooks, skill problems) are not shown. The agent does not
  replay notices, so the line is gone after a reload.
- Steer/queue inputs get a local id and are re-keyed to the agent's id from the submit
  response; `session/inputState` updates that arrive earlier are buffered.
- A steer first reads `_querymt/session/runtimeState` for the active run id; it is sent as
  a queued input only when the run is not `steerable` or is `cancel_requested`. A run that
  is `closing` (finishing) still takes the steer: the agent answers `queued` at position 1
  and runs it as the next turn, ahead of input queued earlier, and the input is shown as
  queued. If that run ends before the steer arrives, the agent refuses it with a
  `turn_control` error of kind `no_active_run` or `run_mismatch`; only after a `closing`
  observation and only for those two kinds (`run_ended_before_steer`), `send` submits it once
  more as a queued input (same content and `client_input_id`, no `expected_run_id`). Any
  other failure, and a failure without the agent's structured error, fails the input: its
  row goes and its text and files leave as `OpenSessionEvent::Undelivered`, which the store
  puts back into the session's draft. The task holds the session open until the answer, so
  this also works after the user went to another session.
- Remove (`discard_queued`, `_querymt/session/discardQueuedInput`) applies to a queued input,
  and to steering the run accepted when the agent advertises `features.steering_discard`
  (`SessionCaps::steering_discard`, `can_withdraw_steering`). Only an answer of `discarded`
  removes the row; `not_pending` (the run applied it, or the turn started) clears the busy
  state and leaves the row to the agent's own notification.
- Pending inputs list in the agent's queue order: the core inserts a newly queued input at
  its reported position among the queued ones (`PendingInputSummary::insert_in_order`, the
  same rule the history summary uses on reload), so a late steer queued first shows first.
- `AgentsStore::send_prompt` hands the text to `OpenSession::send` for every delivery; it
  records nothing about the model.

## Options

- `OpenSession::set_option(config_id, value, model, follow: Option<String>)` sends
  `session/set_config_option` (an empty `config_id` is the mode of an agent that only has
  `session/set_mode`). For `model`, `value` is a selection key and `model` its catalog
  entry: the model's id goes on the wire and the entry (without `availability`) in
  `_meta.querymt.modelEntry`, so the model on the chosen mesh node is sent. The option is
  in `view.pending_options` until the agent answers; a failure adds a "Could not change …"
  notice.
- **Model changes are serialized per session.** While `model` is pending,
  `set_option("model", …)` only stores `model_wanted` (`WantedModel`: key and catalog entry; the last one wins). When the
  pending change ends, success or not, `send_model_wanted` sends it unless the session
  already has that model (id and node).
- `follow = Some(before)` marks a mode change the user made in this app, `before` being
  the intended model when it was made. Only when the agent confirms it does the session emit
  `ModeChanged { mode, before }`; `apply_config`,
  `current_mode_update` and loads never do, so a mode change from the agent or another
  client never switches the model. `SessionView::mode_change_pending` tells whether such a
  change is unconfirmed (`mode` for `session/set_mode`, else the mode option's id in
  `pending_options`); while it is, the store drops model picks and the surfaces show the
  model control busy.
- The store side (`AgentsStore::set_session_option`,
  `apply_session_model`, `follow_mode`) decides which model a mode change switches to; see
  "A session follows its mode" in [ui.md](ui.md).

## Detached remote sessions

OpenSpec change `show-detached-remote-sessions` (archived as
`openspec/changes/archive/2026-12-04-show-detached-remote-sessions/`, decisions 4–6 are the
desktop side); accepted behaviour in `openspec/specs/desktop-remote-sessions/spec.md`.

- **What the load said lives on `SessionView`.** `load_parts` parses
  `_meta.querymt.remoteAttachment` with `RemoteLink::parse` into `view.remote_link:
  Option<RemoteLink { node_id, node_label, detached: Option<Detached> }>` (`src/session.rs`).
  `state: "attached"` gives `detached: None`, `"detached"` gives `Detached { retry_after
  (from retryAfterMs), loaded_at, still_unreachable: false }`; an unknown state or a missing
  `nodeId` parses as `None` (never guessed). `node_name()` is the label, else the id.
  `loaded_at` is `session::Instant`, `std::time::Instant` natively and `web_time::Instant`
  on wasm (std's panics in the browser).
- **An empty `configOptions` keeps the controls.** `after_load` applies the response's
  options only when the list is non-empty: a detached load without recorded options says
  nothing about them, so the model, mode and effort controls keep what they show.
- **Reconnect is on `OpenSession`** (`src/session/open.rs`). `can_reconnect` needs
  `caps.remote_attach` and a detached link; `reconnect(origin)` /
  `reconnect_at(origin, now)` send `_querymt/remote/attachSession { session_id, node_id }`
  with at most one in flight (`ReconnectState::{Idle, Running { origin }}`;
  `reconnecting()` is true only for a manual one, which is what the button shows busy).
  `ReconnectOrigin::Automatic` runs only when `may_retry(now, last_auto_reconnect,
  detached)` allows: not before `retry_after` counted from `loaded_at`, and at most once per
  `AUTO_RECONNECT_INTERVAL` (30 s) counted from the last automatic attempt, else the load.
- `finish_reconnect` applies a result only if `load_seq` is unchanged and the session is
  still detached. `attached: true` clears `detached`, applies the reply's `config_options`
  and reloads; otherwise a manual attempt sets `still_unreachable` and an automatic one
  leaves the view as it was.
- `note_owner_reached` clears `detached` when a prompt (`finish_prompt`) or an option
  change (`set_option`) succeeds: the agent connected the owner on demand.
- The surface side (the notice, the button, the window-activation trigger) is in
  [ui.md](ui.md), "Detached remote session notice".

## Turns, undo and fork

Turn helpers (`turn_range`, `turn_text`, undo targets, fork points, turn patches) work on the
projection's turn slices, not by scanning for user rows. `turn_patch(range)` builds the
`TurnPatch` of the files a turn changed, named relative to the session's `cwd`
(`src/session/patch.rs`, shown by the diff viewer in [ui.md](ui.md), "Diffs");
`turn_signature(range)` is its cheap identity (the `uid`s of the edit calls, a `Vec<u64>`) and
`calls_with_diffs(ids)` returns the expanded calls drawn as a diff (edits, and calls whose
result is a patch, such as `git diff`). Undo rolls back a whole run to its
first user message id; fork uses the turn's last agent-identified reply (D7). A fork is asked
for by identity, not row position: `turn_key(end)` names the turn and `fork_point(end)` the
message, and `fork_target_of(turn, message_id)` later returns the `ForkTarget` only while that
turn still exists, is not reverted, and still forks at that message (rows may have moved when
an older page loaded, or the turn changed, before the request is taken up).

## Testing

- `src/session/golden.rs`: ported gpui scenarios compared with `tests/golden/session/`
  (update deliberately with `UPDATE_GOLDEN=1` and review the diff), plus QueryMT's
  `testing::golden_cases()` checked for core errors, empty turns and incremental-vs-rebuilt
  equality.
- `src/session/view_tests.rs`: input wiring and turn tables.
- `src/store/open_tests.rs`: several sessions open at once, routing, sharing, lifetime,
  reconnects (spec `open-sessions`, still a delta spec in
  `openspec/changes/add-quick-session-panel/specs/`, not yet in `openspec/specs/`), and
  each mode's pick (`mode_models`): a pick in a session sets the mode's model, a session
  starts on its mode's model, and a launch, a prompt or opening a session sets nothing.
- `src/session/open.rs` (its own tests): model changes asked for during a pending one (the
  waiting one is still sent after a failure, and not when the session already has it), a
  model confirmed during a mode change leaving the destination mode's memory alone, and the
  automatic reconnect gate (`may_retry`: 30 s, `retryAfterMs`, both, a clock gone back).
- Detached remote sessions: `RemoteLink::parse` in `src/session.rs` (`undo_tests`);
  `src/session/view_tests.rs` (a detached reload keeps the controls);
  `src/store/open_tests.rs` (a model change or a prompt that succeeds clears the detached
  state, a failed change keeps it, automatic reconnects spaced by an injected clock);
  `detached_tests` in `src/ui/session_view/chrome/tests.rs` (the notice, Reconnect by mouse and keyboard,
  window activation and its gates).
- `src/ui/mode_follow_tests.rs`: a session's model follows its mode, driven through
  `SessionPane::cycle_session_mode` against the store's fake RPC (change `gpui-mode-models`):
  the model request waits for the mode's confirmation, a mode without a model keeps the
  session's, the agent already on the target, round trips through the modes (also before a
  model change is confirmed), another session's pick not leaking in, two quick mode
  changes, a failed mode change, a mode change reported by the agent (no switch), a pick
  during a mode change (the control is busy: no request, no pick) and a mode change during
  a running turn.

## Files

| File | Purpose |
|------|---------|
| `../src/session.rs` | The `SessionView` struct, display types (`Item`, `ItemKind` including `Command` (with its decoded `reply`) and its `CommandState`, `ToolCall` with its `view()` and `args()` and its `image` (`ToolImage`: the preview an ACP `image` block of the tool content carries, its size and the original's from `_meta.querymt.imagePreview`, read by `build_tool_call` in the projection); `command()` is the shell command, an argument vector's program and arguments each quoted as one shell word), the load's remote attachment (`RemoteLink`, `Detached`), the wasm-safe `Instant`, and the session module root. |
| `../src/session/open.rs` | `SessionKey`, `SessionRef`, `Delivery`, `Link`, `OpenSession` and its events; building `mcpServers` for `session/load` and guarding load titles against newer patches; config options and serialized model changes (`WantedModel`, `model_inflight`, `intended_model`); the per-mode model memory (`mode_model`, `leave_mode`); reconnecting a detached remote session (`ReconnectOrigin`, `may_retry`, `note_owner_reached`). |
| `../src/session/view.rs` | `impl SessionView`: queueing, flushing, prompts, inputs, title presence in the header (`effective_title`), loads (`remote_link`; an empty options list keeps the controls), turn tables (including `turn_patch`, `turn_signature`, `calls_with_diffs`), failed prompts' records (`record_failure`, `failure`, `dismiss_failure`), option lookups (`mode_option`, `mode_change_pending`); `next_client_id`. |
| `../src/session/patch.rs` | `TurnPatch`: the patch text of each file a turn changed (`diffy`), line anchors and the unanchored marker, and the composition of successive edits of one file; UI-free. |
| `../src/session/ansi.rs` | `StyledText`: terminal output without escape sequences, with colour and style runs; carriage returns and erase-line applied to a line of cells (a carriage return with nothing after it on its line changes nothing); UI-free (`anstyle-parse`). |
| `../src/session/failure.rs` | `PromptFailure`: a failed `session/prompt` read from its error (`data.kind` → title, the provider's own `message`, provider, model, `retryable`; an error without data by its words), the prompt's content for Retry, and what Copy and Copy with details put on the clipboard (the raw `{code, message, data}` indented). UI-free. |
| `../src/session/fit.rs` | What the generic tool card shows, laid out once: `json` fits a value to a width (`RESULT_WIDTH`, `ARGS_WIDTH`) as JSON with the same keys in the same order (a container that fits on one line, objects of the same keys in an array as aligned columns, long arrays of short scalars filling their lines), `align_tabs` lines up the columns of tab-separated text (not with escapes or other control characters), and each line's hang, where its wrapped rows continue (`Fitted::hangs`, `hang_of`); UI-free. |
| `../src/session/result_view.rs` | `ResultView` (shell envelope, JSON, patch, search hits, path lists, text) derived once in `ToolCall::set_output` with the tool name, kind and failed state (a failed or shell call without the envelope is `Text`; the projection derives it again when it marks a call interrupted); `ArgsView` derived once in `ToolCall::set_input`; the layouts of `fit.rs` for the generic card are made there too (`JsonView::layout`, `TextView` with its hangs, `ShellView::json` for a tool that is not the shell, `ArgsView::fitted`); UI-free. Shape checks are bounded (`MAX_PARSE_BYTES`): a larger result stays text, except the shell tool's envelope, which the agent bounds. A long shell result is the envelope followed by the agent's truncation notice, so for a shell call the JSON is read leniently (`leading_json`: the first value and the text after it) and the card survives truncation. `ShellView::notes` keeps what the result says besides the output: the envelope's `note` (a timeout) and the text after the envelope (the truncation notice, which names the full-output file when one was saved, or the error saving it; with `overflow_storage = "discard"`, or `"data_dir"` without a `data_dir`, it names neither, and the full output is not recoverable; `"temp_dir"` saves it under the system temp directory and names that file); other tools still need the whole text to be one JSON value. `is_shell_tool(kind, name)` (with `strip_run`, which drops an ACP `Run ` prefix) is the one rule for a shell call, shared with the transcript's shell card. |
| `../src/session/accept.rs` | `accept_delegation_result`: `AcceptArgs` (delegation id, result commit), `AcceptView` (the result text read into an `Outcome`: integrated with commit, branch and parent, already integrated, nothing to integrate, conflict with paths, refusal with code, message and paths; the changed paths; the worktree sentence as a `FollowUp`), `ResultView::Accept` when the text is one the agent writes (`describe` in `agent-services` `accept_delegation_result.rs`), else it stays text; `AcceptAsk` (a permission request's arguments and `_meta.querymt.acceptReview`); `DelegationRef` (agent, objective, child session). `SessionView::delegations` maps delegation ids to `DelegationRef` from the core header's subagents (`_meta.querymt.delegationId` of each `subagent_update`, snapshot and live alike), rebuilt in `refresh_header` only when it changed. UI-free. |
| `../src/session/question.rs` | The `question` tool: `questions` reads the arguments into `Question`s (header, text, options with descriptions, single or multiple choice; `ArgsView::questions`), `AnswersView` the result (`Answered` per question, or `Declined` / `Cancelled` from the failed call's "User declined question" / "User cancelled question"; `ResultView::Answers`, also for a failed call), `per_question` matches answers to questions by position, else by text, `is_typed` tells a typed answer from an option, `row_summary` is the row's subtitle. UI-free. |
| `../src/session/worktree_reply.rs` | `WorktreeReply`: the `/worktree` reply JSON decoded leniently by subcommand (field names of `agent-services` `worktree/ops.rs`; a result entry keeps its `baseline`, a merge its `follow_up` (`FollowUp`: archived, removed, the failing step's message) apart from the warnings; a `gc` report as `GcReply`, grouped once into sections (removed, checkout missing, refs expired, then kept by reason with `recovery_needed`, `check_failed` and `refused` first) with the headline and title wording as pure functions, and an unknown action or a missing `entries` list left as `Json`), falling back to `Json`; stored in `ItemKind::Command.reply`, set in the projection; UI-free. |
| `../src/session/projection.rs` | Incremental projection of `SessionCore` turns into `Item` rows, including command rows (`CommandReply` entries and `pending_command_row`). |
| `../src/session/overlay.rs` | Client-only session state the reducer leaves out. |

Related: [agent-connection.md](agent-connection.md) for how inputs are routed to a session,
[ui.md](ui.md) for `SessionPane`, which shows one, [mcp-servers.md](mcp-servers.md) for the
MCP servers a session is opened with.
