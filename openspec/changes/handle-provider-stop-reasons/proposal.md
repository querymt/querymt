# Proposal

## Why

Providers report more ways to end a reply than the agent acted on.

- A reply the provider reports as broken (Anthropic `schema_enforcement_failed`, Gemini `MALFORMED_FUNCTION_CALL`) was used: its tool calls could run, or the run counted as completed. The agent marks `edit`, `multiedit` and `replace_symbol` as strict by default, so the Anthropic value is reachable with stock settings.
- A refusal by OpenAI or Codex, and a blocked Gemini prompt, looked like a normal end or a broken stream.
- ACP clients got `end_turn` for a refusal, and the declined turn stayed in the conversation. Providers keep declining a conversation that holds one, so the session could stay stuck.
- The Rust `chat()` read the stored history. It returned an empty string for normal replies, could return an older reply, and found nothing for a remote session.
- Delegations compared the ACP stop reason, which says `end_turn` for a reply the provider broke off.

## What Changes

- Every documented stop reason of each provider maps to a finish reason, with one mapping for streamed and non-streamed replies. Unknown values are logged.
- The turn loop acts on the finish reason (design D2): a failed reply is discarded and requested again, a refused reply never runs its calls.
- **BREAKING (ACP):** a refusal ends the prompt with `refusal` instead of `end_turn`.
- **BREAKING (behaviour):** a declined turn is left out of later requests. The transcript and undo keep it. A note names the files it changed.
- **BREAKING (Rust API):** `Agent::chat` and `AgentSession::chat` return the text of their own run, or an error that downcasts to `RunOutcome`. A run that stops on a limit is an error. Built-in commands return their answer.
- **BREAKING (Rust API):** `RunOutcome::Stopped` carries the stop type and reason; `CycleOutcome::Stopped` loses `stop_reason`; `latest_assistant_message` is removed; `parse_openai_sse_chunk` takes an `OpenAIChatStreamState`.
- **BREAKING (behaviour):** a delegate whose reply was broken off is a failed delegation, and a scheduled run that was declined or broken off counts as failed.
- Gemini streams report pending tool calls when the finish reason comes in a chunk of its own.

## Non-goals

- Resuming Anthropic `pause_turn`: it needs server tools, which the agent does not send. The run stops.
- Codex `end_turn: false`: it still fails with a clear error.
- Falling back to another model after a refusal.
- Taking back text a client already showed when a reply is requested again.
- Showing the provider's explanation in QueryMT Desktop, which does not show ACP notices.

## Capabilities

### New Capabilities

- `run-outcomes`: what a finish reason does to a run, and what in-process callers, delegations and schedules learn about its end.

### Modified Capabilities

- `anthropic-messages-protocol`, `openai-responses-protocol`: finish reasons.
- `acp-session-updates`: the `refusal` stop reason.
- `run-history-consistency`: declined turns.

## Impact

- `querymt`: `ChatOutput::refusal`; a stream that ends with an error finish reason is a failed response.
- `qmt-anthropic`, `qmt-openai` (and through it zai, mistral, groq, openrouter, deepseek, kimi-code, alibaba, moonshot, xai), `qmt-codex`, `qmt-google`, `qmt-mrs`.
- `querymt-agent-core`, `-protocol-types`, `-kernel`, `-acp`, `-worktree`, `-delegation`, `querymt-agent`, `querymt-gpui`.
- Prompt replies between mesh nodes carry `_meta.querymt.runOutcome`. All nodes of a mesh run the same build already. The session database does not change.
- Python: `chat()` raises for a run that did not complete.
