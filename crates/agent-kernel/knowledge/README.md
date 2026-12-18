---
id: pilot-agent-map
title: querymt-agent knowledge map
description: Entry point to the reviewed concept notes for the agent runtime, session storage, the tool system and repository knowledge.
tags: map, orientation, agent
---

# querymt-agent knowledge map

Reviewed concept notes for selected subsystems of the agent crates (`querymt-agent` was
split into `agent-protocol-types`, `agent-session-core`, `agent-core`, `agent-index`,
`agent-knowledge`, `agent-sqlite`, `agent-services` and `agent-kernel`; `crates/agent` is
the public `querymt-agent` facade). Each note explains how the subsystem works and
which invariants matter, then points at source. Read the note first, then open only the
files it names.

| File | Purpose |
|------|---------|
| [execution.md](execution.md) | How one prompt turns into model requests, tool calls, compaction and a final stop, including how a request is sized against the context window and how a summary request is fitted to its model (`crates/agent-kernel/src/agent/execution`, `crates/agent-kernel/src/session/context_budget.rs`). |
| [tools.md](../../agent-services/knowledge/tools.md) | How tools are defined, normalized, validated, scheduled and permitted (`crates/agent-services/src/tools`). |
| [sessions.md](../../agent-services/knowledge/sessions.md) | How sessions, events and history are stored (including the shared content store), deleted with their remote copy, pruned, compacted (with the compaction model's caps) and leased (`session/` in `agent-core`, `agent-kernel`, `agent-services` and `agent-sqlite`). |
| [config.md](../../agent-config/knowledge/config.md) | How an agent TOML config is loaded, interpolated, validated and anchored; tool selectors, permissions, `[[delegates]]` / `[agent.delegation]` and the deprecated quorum shape (`crates/agent-config/src/config`, `crates/agent-core/src/config`). |
| [delegation.md](../../agent-delegation/knowledge/delegation.md) | How a delegation is claimed, run in a child session or isolated worktree, summarized, verified, completed or cancelled, including the stall watchdog that cancels silent delegates and what becomes of an isolated worktree when a delegation is cancelled or fails (`crates/agent-delegation/src`). |
| [profiles.md](../../agent/knowledge/profiles.md) | How named agent profiles are cataloged, validated, materialized into runtimes, hot-reloaded and bound to sessions (`crates/agent/src/profiles.rs`, `crates/agent-kernel/src/profile_host.rs`). |
| [providers.md](../../agent-providers/knowledge/providers.md) | How the providers package plugs in as the auth, models and recipes extensions and what stays in the kernel (`crates/agent-providers/src`). |
| [repository-knowledge.md](../../agent-knowledge/knowledge/repository-knowledge.md) | How repository knowledge is wired into prompts and `index` results (`crates/agent-knowledge`, `crates/agent-kernel/src/agent/repository_delivery.rs`). |

Conventions used by the notes:

- Every path in backticks is relative to the repository root.
- A "Source" line lists the files a claim rests on, so a reader can verify it.
- These notes are advisory evidence. They never override `AGENTS.md` or the code.
