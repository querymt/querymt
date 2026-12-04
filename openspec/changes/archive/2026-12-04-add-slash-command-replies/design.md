# Design

## Context

See proposal.md for the motivation. Agent paths are under `crates/`; app paths are relative to `crates/querymt-gpui`.

- **From `add-slash-command-records`** (in `querymt-agent-protocol-types`, re-exported as `querymt_agent_core::events` and `querymt_agent_core::replay`):
  - `SlashCommandRecord`, and `slash_command: Option<SlashCommandRecord>` on `WorktreeCommandOutput`, `WorktreeCommandCompleted`, `WorktreeOwnershipTransferred` and `WorktreeArchived` (always `None` so far), plus `code` on `WorktreeCommandOutput`;
  - `AgentEventKind::SlashCommandReply { slash_command, text, code }`, ephemeral, never emitted so far;
  - `replay.rs` `stamp_slash_command(update, record, error)`, already called by `replayable_updates` for those five events. The two announcements pass no error;
  - `UserMessage.slash_command`, `CompactionEntry.slash_command` and the descriptor in `SlashCommandView` (`effect: Option<SlashCommandEffect>`).
- **`/compact`:** `agent-runtime` `session_actor.rs` `execute_prompt_inner_unboxed` handles it before the prompt is stored. It runs inside a run: `start_run` emits `RunStarted` first. `CompactionOutcome::NothingToCompact` and `CompactionOutcome::Blocked` emit only `AgentEventKind::HookNotice`, which reaches only the clients that advertise notices and is never replayed.
- **`/worktree`:** `agent-runtime` `handle/ext_worktree_ops.rs` `handle_native_worktree_prompt` runs before the session actor, outside any run. Its outcome is one of:
  - the transient `WorktreeCommandOutput`;
  - the durable `WorktreeCommandCompleted` (`NativeCommand::durable_reply`: `publish`, `archive`, `remove`, `recover`, `handoff`, `merge`);
  - an announcement on the issuing session's own stream, which then is the reply.
- **Announcements:** `HandoffHost::announce_handoff` and `OwnerHost::announce_archived` are trait methods declared in `agent-services` `worktree/ops.rs` and implemented by `LocalAgentHandle`. `WorktreeOps::handoff_announced`, `archive_announced`, `merge_announced` and `remove_announced` call them; the last three take `by_session`, the session that issued the command.
- **Session view:** `updates.rs` `assistant_chunk` turns every `agent_message_chunk` into an `AssistantMessage`. `compaction_key` creates a compaction entry without a record; `compaction_update` sets the record when an update carries one. `client.rs` `prompt_completed` settles a prompt the agent never echoed (`settle_unechoed_prompt`). `store.rs` `Store::push` lets only user messages and compactions open a turn outside a run.
- **App:** `ItemKind::User` has `command`, `Compaction` has `requested`. `src/session/projection.rs` `project_turn(cache, fetches, notices, turn)` builds a turn's rows; rows are rebuilt only when their turn's revision changes. `src/session/commands.rs` has `recognise` and `CommandTraits::is_action` (used only by tests until this change).

## Goals / Non-Goals

**Goals:**
- Every recognised command leaves a record on the update that delivers its outcome.
- A client never shows a command's reply as model output, and never keeps a prompt bubble for a command that was answered.

**Non-Goals:**
- See proposal.md.

## Decisions

### D1. `SlashCommandReply` covers `/compact` outcomes without a compaction

- `execute_prompt_inner_unboxed` emits `SlashCommandReply` instead of `HookNotice` for `CompactionOutcome::NothingToCompact` (no code) and `CompactionOutcome::Blocked` (code `blocked_by_hook`).
- It is emitted with `emit_event` on the session's ordered stream. The interactive reply carries the stream's tip, so the update precedes the prompt response like the worktree output does.
- The run is still active, so the live update gets the run's id. In the session view it joins the run's turn, and the agent's state updates end the submission.
- The reply reaches every client; the notice reached only clients that advertise notices. Neither is replayed, so a reload shows the same as before.
- Every other `/compact` outcome already has a compaction to carry the record (`Completed`, `PriceLimit`, failed, cancelled) or fails the request (provider not buildable before the start).
- Alternative considered: leaving the notices. Rejected: the client would keep an unanswered `/compact` prompt with no record, and would have to recognise it by its text.

### D2. Worktree replies and announcements carry the record

- **One constructor.** `slash_commands/builtin.rs` gets `BuiltinInvocation::record(client_prompt_id)` (`source` `builtin`, `effect` `action`). The `/compact` branch, which builds the record inline today, and the worktree handler both use it.
- `client_prompt_id_from_meta` moves from `session_actor.rs` to a `pub(crate)` place both the actor and the worktree handler can call.
- **Handler.** `native_worktree_command` returns the `BuiltinInvocation`, so the handler has the arguments as typed. `handle_native_worktree_prompt` builds the record after the locality and previous-owner checks; those fail the request and produce no record. It sets the record, and `code`, on `WorktreeCommandOutput` and `WorktreeCommandCompleted`. A usage error is a reply, so it carries the record too.
- **Through `agent-services`.** In `worktree/ops.rs`:
  - an `Issuer { session_id, slash_command }` value replaces `by_session: Option<&str>` in `archive_announced`, `merge_announced`, `remove_announced` and the private functions under them (`archive_after_merge`, `remove_after_merge`, `remove_inner`, `announce_archive`);
  - `handoff_announced` gains `Option<&SlashCommandRecord>`; the previous owner is always the issuer there;
  - `HandoffHost::announce_handoff` and `OwnerHost::announce_archived` gain the record. `LocalAgentHandle` and the two test hosts (`service.rs`, `ops_merge_tests.rs`) follow.
- The record is borrowed through these functions and cloned once, where the event is built.
- **Only on the issuer's own stream.** `announce_archive` passes the record on only when the workspace's owner is the issuing session. This one place serves `archive`, `merge --archive`, `merge --remove` and `remove --archive`. When the owner is another session, its announcement has no record and the issuer gets `WorktreeCommandCompleted` with the record.
- **Error code of an archived announcement.** `replayable_updates` passes the refusal's code as the error for a `WorktreeArchived` whose `removal` is `Refused` and whose `merged` is absent. That is `remove --archive`: the command failed. After a merge (`merge --remove`) the command succeeded and its follow-up is stated in the text, so there is no code. The code is stamped only when the event has a record.
- **Callers that pass no record:**
  - `WorktreeOps::handoff`, `archive`, `merge` and `remove`, which the ACP extension methods use;
  - the delegation handoff in `delegation/core.rs`, which calls `announce_handoff` itself;
  - `announce_recovered_handoff`.
- Alternative considered: sending a second, empty reply that only carries the record. Rejected: an older client would show an empty message.
- Alternative considered: setting the record on the announcement from the handler, after the operation returns. Rejected: the announcement is durable and already published by then.

### D3. Session view: command reply entries and the pending prompt

- `entry.rs`: new `EntryKind::CommandReply(CommandReply { message_id, slash_command, text, code })`, with the derives and serde attributes of the other entry types. `EntryKind` is `#[non_exhaustive]`. `code` stays a string: it is an open wire value.
- `updates.rs`: `apply_update_inner` routes an `AgentMessageChunk` with `slashCommand` to a new `command_reply_chunk`. It has its own id index, so it never merges with `assistant_chunk`'s "newest id-less assistant message" rule.
  - A chunk with a message id joins the reply with that id.
  - A chunk without one always starts a new reply. Two `/worktree list` replies stay apart.
- **Pending prompt.** When a record that names a client prompt id is first set on an entry, the pending prompt with that id is removed (`client.rs` `drop_unsent_prompt`) and `idx.prompt` points at the entry.
  - For a command reply that is when the entry is created.
  - For a compaction it is the `compaction_update` that first carries the record. It need not be the update that created the entry.
- **Completion.** `prompt_completed` treats "the prompt's entry is a command reply or compaction that is not in a run's turn" as answered without a run, so `RunState::Submitting` still ends. Today that signal comes from `settle_unechoed_prompt` finding the prompt pending, which no longer happens. In QueryMT only `/worktree` answers this way; `/compact` runs inside a run (D1).
- **Turns.** `store.rs` `Store::push` adds `EntryKind::CommandReply` to `opens_turn`. With a run id, or with a running run, it joins that run's turn through the existing rule.
- `snapshot.rs` keeps skipping prompts settled without a run on reload, for agents that send no records.

### D4. App: a command reply is a new row kind

- `ItemKind::Command { name, arguments, output, state }` with `CommandState::{ Running, Done, Failed }`.
- From `EntryKind::CommandReply`: `Done`, or `Failed` when `code` is set; `output` is the reply text.
- Output that parses as a JSON object or array is re-serialized with indentation at projection time. `/worktree` replies are one line of compact JSON today, which is unreadable in a capped block. Other text, a bare JSON number or string included, is shown as it is.
- The projection match gains the arm; the existing `_ => {}` arm stays, because `EntryKind` is `#[non_exhaustive]`.

### D5. App: a local prompt that names an action command is a command row in progress

- For a `UserMessage` whose status is pending or failed, the projection asks `commands::recognise(text, commands)` and `CommandTraits::of`. A command for which `is_action()` holds becomes `ItemKind::Command` with `Running`, or `Failed` with the prompt's error as output.
- The test is `is_action()`, never `!is_prompt()`. A command without a descriptor stays a prompt bubble while pending, so it does not show as a command row and then turn into a bubble when the response arrives.
- This uses the catalog at the moment of sending, for a prompt this client just created. It is not history classification: a confirmed message is never recognised from its text.
- `project_turn` gains a `commands: &[SlashCommandView]` parameter. Its two callers (`rebuild_in_place`, `reassemble`) pass `core.header().available_commands`.
- A row is classified when it is built. Rows are rebuilt only when their turn changes, so a catalog that arrives after the prompt was sent does not reclassify its row.
- A pending `/compact` becomes a command row in progress, and the compaction that carries its record replaces it (D3), so no `/compact` prompt bubble is left next to the compaction row.
- Alternative considered: leaving the prompt bubble until the reply arrives. Rejected: `/compact` can take many seconds, and the bubble says "this was sent to the model".

### D6. App: the command row's look

- Left-aligned in the agent's column, full width.
- First line:
  - `IconName::SquareSlash` in `p.muted`;
  - `/name` in `p.text`, arguments in `p.muted`, both in the code font the tool output uses (`kit::mono_family`, `kit::mono_scale`), truncated, with the full text in a tooltip;
  - at the end, a spinner for `Running`, nothing for `Done`, `IconName::CircleAlert` in `p.danger` for `Failed`.
- No fill; a 1 px `p.border` outline at the theme radius. It reads as a record of an action, not as a message.
- Output: under the row, in the tool-output block (`code_block`, `clipped_with_more` with `Density::output_lines`), with Copy on hover. A row without output has no block.
- Tokens only; both densities use the same row, with the 26 px chip height of tool rows in compact density.

### D7. App: consumers of the new row kind

- `src/quick/activity.rs` `observe`: `ItemKind::Command` ends the scan, like `ItemKind::User`.
- `src/ui/session_view.rs`:
  - `activity` gives "Running /name…" for a `Running` command row;
  - the row signature `sig`, the row-kind label in `ScrollProbe::row_built` and the row's render match gain the `Command` arm. `row_built` and the render match are exhaustive.
- `src/session/golden.rs`: a `Row::Command`; its `rows` match is exhaustive too.
- `src/session/view.rs`: no change. `closing_row` looks for an agent or work row, so a turn that holds only a command row gets no turn footer (copy, fork, diff).
- `src/ui/find.rs`: no change. A command row has no Markdown view, like a tool row.

## Risks / Trade-offs

- **A reply during a run lands inside the running turn.** → Accepted; it is the existing rule for content without a run id, and `/worktree` is the only command that can do it.
- **A transient reply disappears on reload while a stored one stays.** → Accepted; it follows the agent's storage, and the spec states it.
- **The `/compact` notice becomes a message (breaking for clients that read the notice).** → Listed in CHANGELOG; querymt-desktop is a listed follow-up.
- **Pretty-printing changes what Copy copies.** → Copy copies the shown, indented text; the content is the same document.
- **A pending row is classified with the catalog known when it is built.** → Accepted; the composer and the palette offer a command only from that catalog, so the catalog is there when the prompt is sent.
- **Signatures in `agent-services` change.** → All implementers and callers are in this workspace and change with it.

## Migration Plan

1. The prerequisites are archived; there is nothing to wait for.
2. No stored data changes: the event fields exist already. Journals written before this change replay without records on replies.
3. Rollback: revert this change. Worktree replies return to assistant messages and the `/compact` outcomes to notices.
