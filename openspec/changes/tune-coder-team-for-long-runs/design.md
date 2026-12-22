# Design

## Context

See proposal.md, Why. The profile is `crates/agent/examples/confs/coder_team.toml`, with prompts in `crates/agent/examples/prompts/coder_team_orchestrator.md` and `coder_team_coder.md`; the reviewer's prompt is inline in the TOML. `crates/agent/src/profiles.rs` `embedded_coder_team_profile_toml` inlines the prompt files, and `coder_team_profile_loads` tests the roster, isolation and workspace settings.

Two things the profile needs do not exist today:

- **Delegates have no hooks.**
  - `DelegateConfig` (`crates/agent-config/src/config/delegates.rs`) has no `hooks` key and is `deny_unknown_fields`.
  - `MemberBuildSpec::hooks` (`crates/agent-config/src/config/member.rs`) is declared and read by nothing.
  - No `MemberInstaller` adds the hooks extension. `crates/agent-hooks/src/extension.rs` `factory` is installed only on the root, by `AgentBuilder::build`.
  - The archived kernel split recorded this as an open question ("Do members run hooks?"). It said a later change would decide, and that the composition root would then add the hooks factory to the members' list.
- **The `stop` hook cannot see the reply.**
  - `StopRequest` (`crates/agent-kernel/src/extension/hook_stages.rs`) carries session, turn, cwd, model, permission mode and stop reason.
  - `transcript_path` is always null (`crates/agent-hooks/src/engine.rs`).
  - So a stop hook cannot check what the orchestrator said.

Hooks already provide everything else a guard needs:
- `pre_tool_use` can block with a reason, and fails closed.
- `stop` can continue a turn up to `[agent.execution] max_stop_hook_continuations`.
- The prompt cache lifetime is `[agent.execution.prompt_cache] ttl_secs`.

## Goals / Non-Goals

**Goals**
- Change the profile's roster, settings and prompts so that small decisions are taken inside the team and only escalations reach the user.
- Let a profile enforce rules on its delegates and on the final reply with hooks, by adding only the two runtime pieces that needs.

**Non-Goals** (design level)
- No new tool and no new middleware. The only tool change is that searches refuse the filesystem root.
- No change to how `delegate` or `accept_delegation_result` behave.
- No hooks in the `coder-team` profile (D5).

## Decisions

### D1. The arbiter is a read-only delegate, not a second reviewer pass

The arbiter is configured `isolation = "shared"`, but the orchestrator always runs it with `handoff_from` the reviewed worktree. A handoff overrides the configured default, so the arbiter sees the code and the open ledger entries it rules on; neither exists in the orchestrator's checkout before the merge. It has read and search tools, plus `repo_knowledge_*` when repository knowledge is on. It uses the orchestrator's model (`claude-opus-5-5`, `reasoning_effort = "high"`). It reads:

- the change's `proposal.md`, `design.md`, specs and `tasks.md`;
- the open ledger entries it is given;
- the code they reference.

It replies with one line per entry and writes nothing. The next delegate in the worktree applies the rulings to the ledger.

```mermaid
sequenceDiagram
    participant O as orchestrator
    participant R as reviewer (worktree W)
    participant A as arbiter (worktree W, read-only)
    participant U as user
    participant C as coder (worktree W)
    O->>R: review D1 (handoff_from D1)
    R-->>O: VERDICT FAIL / NEEDS-DECISION DEV-7, DEV-9 / NEEDS-CODER ...
    O->>A: handoff_from D1: rule on DEV-7, DEV-9 (entries verbatim, options)
    A-->>O: RULING DEV-7: (b) / ESCALATE DEV-9: changes design D4
    O->>U: one question call: DEV-9 with options and recommendation
    U-->>O: DEV-9: (a)
    O->>C: handoff_from D1: rulings verbatim + NEEDS-CODER work
    C-->>O: Done / Checks / Deviations / Handoff
    O->>R: review D1 again
```

Alternatives:
- *The reviewer decides more.* The reviewer is the party whose findings created the question, and it has a large review context. A separate member with a clean context and a fixed authority is easier to bound and audit.
- *A writable arbiter that edits the ledger.* A shared-checkout writer would edit the orchestrator's checkout, which the team never does. Read-only plus "the next delegate records it" keeps one writer at a time.
- *An arbiter in the shared checkout.* It would check the reviewer's premises against the code from before the change, and could rule on the wrong version without noticing.
- *Passing the worktree path in the task.* The delegation result does not name the path, and nothing would tie the ruling to the reviewed state. The handoff costs one more ownership transfer per batch.

### D2. Authority is fixed in the prompt; the reviewer no longer escalates

The reviewer tags every open decision `NEEDS-DECISION`. The arbiter is the single filter between the team and the user.

- **It escalates** what the proposal lists: changes to a spec requirement, a design decision, a public API, a wire shape or error text, or a test assertion or name. It also escalates whatever it cannot decide from the plan and the code.
- **It may decide** everything else, including Verify lines and task text in `tasks.md`.

This is the line the user drew on day five of the run; the ledger shows 61 decisions taken under it.

The arbiter's prompt also asks it to check the reviewer's options against the code. A wrong premise in a question is the cheapest thing to catch before it reaches the user.

Alternative: keep `NEEDS-USER` on the reviewer for "obvious" product calls. Rejected because two routes to the user bring back the per-review interruptions. The arbiter's extra pass costs one short delegation per batch.

### D3. Orchestrator in build mode with a read-only tool list

The `coder-team` orchestrator's `tools` already exclude every editing and shell tool, so plan mode adds no protection; the tool list is the enforcement. With `enforce-agent-modes`, plan mode would refuse `accept_delegation_result`, and delegates of a plan-mode session would start read-only, which stops the coder.

The `agent_mode` reminder entry is removed. The orchestrator's prompt carries its role in every mode.

Alternative: keep plan mode and make `accept_delegation_result` exempt in `enforce-agent-modes`. Rejected because it couples this profile to that change's tool classification.

### D4. Thresholds are percentages tuned for the pinned 1M-token models

The context middleware (`crates/agent-middleware/src/context.rs`) takes only percentages. The profile pins Claude models with 1M-token windows, so the old coder warning at 30% was about 300k tokens. Coders averaged a 228k peak, and 80 of 127 sessions passed 200k.

New values:

| Member | Warn | Compact |
|---|---|---|
| Orchestrator | 25% (~250k) | 30% |
| Coder | 15% (~150k) | 25% |
| Reviewer | 15% (~150k) | 25% |
| Arbiter | 30% | 40% |

The orchestrator's compaction now actually fires: before, it peaked at 463k against 800k. A comment in the TOML states the assumption, so a user who swaps in a smaller model knows to raise the values. Absolute budgets are a non-goal.

### D5. Rules live in the prompts and the tools, not in profile hooks

The profile declares no hooks.

- **Editing habits** (coder, reviewer) and the **run status line** (orchestrator) are prompt rules.
- **Searching from `/`** is refused by `search_text` and `glob` themselves (`resolve_walk_root` in `crates/agent-services/src/tools/path.rs`), for every profile. A path that resolves to the filesystem root is refused unless the working directory is the root. The home directory is allowed, because there can be valid reasons to search it.

Alternative: inline `sh` hooks in the profile (`pre_tool_use` on `shell` and on the search tools, `stop` on the orchestrator). An earlier version of this change had them. Rejected because:
- matching shell commands with patterns both misses edits and blocks harmless commands;
- hook commands run through `cmd` on Windows, where a failing `pre_tool_use` hook blocks every call;
- a root or a member with active hooks refuses delegations from mesh peers;
- each member needs its own copy of the script.

### D6. Delegate hooks: config key and a hooks member installer

- `DelegateConfig` gains `#[serde(default)] pub hooks: HooksConfig`. It is validated with the same function as `[agent.hooks]`, and errors are prefixed with the delegate id.
- `MemberBuildSpec::from_delegate_config` copies it into `MemberBuildSpec::hooks`, which gets its first reader.
- `crates/agent-hooks` adds a `MemberInstaller` (`HooksMember`). For a member whose `hooks` is non-empty it calls `MemberBuilder::extension(factory(Hooks::from_config(member.hooks, base_dir)))`. It is listed by the composition root next to the other installers, in `crates/agent/src/api/agent.rs` where the root's `hooks::extension::factory` is added.
- A member without hooks gets no extension, so today's behaviour is unchanged. `crates/agent/src/runtime_tests/member_parity.rs` `member_gets_what_its_parent_provides` keeps its accepted difference for a member without hooks; a new case covers a member with hooks.
- `base_dir` is the config file's directory, as for the root.
- `.agents` profiles and `querymt/agents/add` members do not get hooks. `from_protocol_plan` does not set them.
- `querymt/agents/add` accepts the keys of a `[[delegates]]` entry. Without a check it would now let a client install commands that run on the host, so it refuses `hooks` the way it refuses `peer`, in the add handler's validation of the `local` description (agent-roster delta).
- Accepting `hooks` there is a later decision, because hooks run arbitrary commands.

Alternative: delegates inherit `[agent.hooks]`. Rejected because the root's hooks are written for the root's tools (for example, a permission hook on `accept_delegation_result`). Inheriting them would silently change every existing multi-agent profile.

### D7. `last_assistant_message` on the stop input

- `StopRequest` gains `last_assistant_message: String`.
- `run_stop_hook` (`crates/agent-kernel/src/agent/execution/mod.rs`) fills it from `Turn::last_reply_text`, which `after_reply` sets from every model reply before anything can drop it: the text parts in order, joined with no separator, without reasoning parts. It is not read from the history: a cut-off reply that is only reasoning is never stored, and the newest stored message is then an older reply.
- `StopCommandInput` (`crates/agent-hooks/src/schema.rs`) gains the field.
- The generated fixture `stop.command.input.schema.json` is regenerated.

The field is required (always present, possibly empty), so hook authors need no null check. Hooks that validate their input strictly against the old schema break; the proposal marks this **BREAKING** and it gets a CHANGELOG entry. Only command hooks can read it: MCP handlers do not support `stop`.

Alternative: fill `transcript_path` with an exported transcript. Rejected because it writes a file per turn and makes the hook parse a transcript format.

### D8. Run state in the orchestrator's todo list

The orchestrator cannot write files, and a state file in the change directory would need a delegate for every update. Session todos persist with the session and survive compaction. The prompt therefore asks the orchestrator to keep the following as todo items, updated after every delegation:

- the worktree delegation id (D1);
- open rulings and escalations;
- round counters: coder runs, reviewer runs, questions asked.

There is no wall time: the orchestrator has no tool that tells the time, so it would have to invent it.

### D9. Check results are tied to a tree id

The coder reports the tree id of its worktree with its check results, and the reviewer reuses them only when it computes the same id. The id is `git write-tree` of a scratch index that holds every file that is not ignored, except `openspec/changes`: ticking tasks and closing ledger entries must not invalidate a test run. The project's scripts, which the reviewer always reruns, cover those records. The scratch index starts from `git read-tree HEAD`, not from a copy of the worktree's index: a copy keeps cached file times but gets a newer time itself, so Git can miss an edit that keeps a file's size.

Alternative: compare `HEAD`. Rejected because the coder does not commit, so `HEAD` stays the same whatever changes after the checks.

## Risks / Trade-offs

- **[Risk] The arbiter over-decides and the plan drifts from what the user approved.** → Its escalation list is fixed. Rulings are recorded in the ledger with `Decided by: arbiter`. The orchestrator's per-task report line lists the rulings, so the user sees them without being asked.
- **[Risk] A model ignores the editing rule or leaves out the status line.** → Accepted: the review still sees every edit, and a missing status line costs the user a look at the reply. A user who wants enforcement adds hooks to a copy of the profile.
- **[Risk] The percentages are wrong for a smaller model substituted by a user.** → A TOML comment, and absolute budgets as a later change.
- **[Trade-off] One more delegation per decision batch.** The arbiter is short-lived: the entries and the plan files. Against the measured 2.3-minute median user answer, plus the 30 h of stops, it is cheaper whenever it resolves at least one entry.

## Migration Plan

- Users of the embedded `coder-team` profile get the new behaviour on upgrade.
- A run in progress continues with its existing sessions: prompts are fixed per session. New delegations use the new prompts. The orchestrator of a running session keeps its old prompt, so an in-flight change needs a new orchestrator session. A worktree that is not merged yet belongs to the session that delegated it, and another session can neither continue nor accept it. So finish, merge or recover that work from the original session before upgrading, then start the new one. Its first step reads `tasks.md` and `deviations.md` as before.
- Existing ledgers with `Contradicts ...:` fields stay readable. The reviewer maps `yes` to `Decision: arbiter` when it next touches an entry.
- Rollback is reverting the profile files. The runtime pieces are additive, apart from the new stop input field.

## Open Questions

- Whether `.agents` profiles and runtime-added members should also accept `hooks`. This is deferred (D6) and needs a trust decision. It does not affect this profile.
