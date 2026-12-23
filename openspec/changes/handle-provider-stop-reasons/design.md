# Design

## Context

Three questions have one type each: why the model stopped (`FinishReason`), how the run ended (`RunOutcome` with `StopType`), and what an ACP client sees (`StopReason`). Each is derived from the one before. No new type is added.

## Decisions

### D1. Providers map, the kernel decides

`FinishReason` gets no new values. `Error` means the reply is not to be used, `Other` that the provider broke it off, `ContentFilter` that it was declined, `Unknown` that the value is new to this build. A provider's explanation travels as the existing `Refusal` message part.

### D2. What a finish reason does

| Finish reason | Tool calls in the reply | Without calls |
|---|---|---|
| `Stop`, `ToolCalls`, `Unknown`, none | run | completes |
| `Length` | answered with an error, then the token-limit stop | stops |
| `ContentFilter` | answered with an error, then the refusal stop | stops |
| `Other`, incomplete | answered with an error, the model goes on | stops |
| `Error` | discarded with the reply, requested again | requested again |

`Unknown` completes because OpenAI-compatible servers send values of their own. `Error` uses the existing retry limits, and the discarded reply is still billed. The stream accumulator turns it into a failed response, so summaries and compaction get the same rule.

`ChatOutput::finished_normally`, `is_final_answer` and `is_failed` state these rules for callers outside the turn loop: compaction, delegation summaries, prompt chains and the CLI.

### D3. A declined turn is dropped when the history is read

`filter_to_effective_history` leaves out a turn whose last reply has the finish reason `ContentFilter`: from its prompt up to the next prompt or compaction. It is the one function that decides what a request contains, so a run, a reload, `/compact` and a handoff agree.

- Nothing is stored for it, so sessions that were refused before this change recover on their next prompt.
- A compaction the turn continued from is kept.
- A delegation's result is stored as user text inside the turn that waited for it. Text starts a turn only in a session that has no structured prompt yet, as older sessions store their prompts. In a session that holds text prompts only, the two cannot be told apart.
- The turn's snapshot record becomes a `declined_turn` notice naming at most 20 changed files.

Alternatives: *Deleting the messages.* Rejected: undo and the transcript need them. *Keeping the turn and sending `refusal` only.* Rejected: ACP promises that the prompt is left out, and the next request would be declined again.

**[Risk]** A refusal late in a long run takes the whole run out of the model's context. The files stay changed and are named.

### D4. One outcome per run

`PromptRun` holds a `RunOutcome`. The ACP stop reason and `run_completed` are derived from it. The reply carries it with the final text in `_meta.querymt.runOutcome`, next to the event tip, and both ACP transports remove the two together.

Alternatives: *Reading the stored history in `chat()`.* Rejected: a cut-off reply may not be stored, a queued prompt may store its reply first, and a remote session is not stored here. *Following the event stream.* Rejected: command replies are transient, and `run_completed` follows the response.

### D5. A failed command is a reply

`/worktree` answers a failure as a successful turn. `chat()` returns that text like any other answer.

### D6. Schedules

A declined or broken-off run did not do its work, so it counts toward the schedule's failure limit and backoff. Reaching a step, turn, price or token limit is a normal end of a cycle.

## Migration

Update all nodes of a mesh together. Rollback: revert the commits; no stored data changes.
