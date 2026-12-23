# Proposal

## Why

The `coder-team` profile carried one OpenSpec change (`split-runtime-into-kernel-and-extensions`) through a 206-hour run, session `01a25d67-ce92-709a-b79f-787b374513c5`. The work was correct, but the run stalled on its user.

- **Questions.** The user answered 330 questions; work stood still for 53.2 h while they were open. 49 of 122 reviews ended in `NEEDS-USER`, and 288 of the 330 answers were text the user copied from a second agent session.
- **Stops.** The orchestrator stopped 45 times and waited 30.3 h for a "continue".
- **Context.** Coders peaked at 228k tokens of context on average.
- **Editing habits.** Coders edited Rust with Python scripts (551 times in the first 34 h) and then, after a prompt rule banned that, with `sed -i` (759 times).
- **Notes.** `deviations.md` grew to 2 MB.

The user wrote the fixes into the run by hand on day five: check tiers, standing decisions and batched questions. The analysis is in `querymt-log/content/posts/letting-the-agent-decide/index.md`.

This change makes those fixes the profile's defaults. It also adds two small runtime pieces for profiles that want to enforce such rules: hooks on a delegate, and the final reply in the `stop` hook input. The profile itself uses neither (design D5).

## What Changes

**Decision policy (profile and prompts)**
- New delegate `arbiter`: read-only, run by `handoff_from` in the reviewed worktree, the strongest model of the team. It rules on the deviations a review leaves open, with bounded authority:
  - It may choose among the options the reviewer gave and may amend `tasks.md` (task text, notes, Verify lines).
  - It must escalate anything that changes a requirement in the change's specs or a decision in `design.md`, a public API, wire shape or user-visible error text, or a test's assertion or name. It must also escalate anything it cannot decide from the plan and the code.
- New reviewer verdict vocabulary:
  - `VERDICT: PASS`.
  - `VERDICT: FAIL` with lines `NEEDS-CODER: <work>` and `NEEDS-DECISION: DEV-<n> <options, recommended option>`.
  - The reviewer no longer sends anything to the user directly.
- The arbiter replies with `RULING DEV-<n>: ...` or `ESCALATE DEV-<n>: ...` per entry. Only escalations reach the user.
- The orchestrator asks the user once per batch, with one `question` call. Each question carries options, a recommended option and the reason for the escalation.
- Deviation entries replace `Contradicts ...: yes | no` with `Decision: reviewer | arbiter | user`, and carry `Decided by:` once ruled.
- Ledger limits:
  - An entry is at most about 150 words.
  - The reviewer moves closed entries to `deviations-archive.md` at the end of each round.
  - Dates and commit ids in the ledger come from tool output (`date -u`, `git rev-parse`), never from memory.

**Round discipline (prompts)**
- Check tiers:
  - While building: only the changed packages, filtered.
  - End of a coder round: the project's full check list, once.
  - Reviewer: reuses the coder's results when its worktree has the tree id the coder reported, and runs the full list itself otherwise. It reruns the Verify lines of the tasks ticked in the round, the checks of the packages its own fixes touch, and the project's scripts.
  - Records-only rounds: no build and no external review tool.
- After decisions are applied, the next coder runs in the same worktree (`handoff_from` the worktree's delegation). The orchestrator merges first only when a task group is done or the next step moves files.
- While a round is in review, the explorer may prepare the next task's inventory in parallel.
- The orchestrator ends every run with one status line:
  - `STATUS: DONE`
  - `STATUS: WAITING-USER`
  - `STATUS: BLOCKED <reason>`
- After each merged task the orchestrator reports one line: coder runs, reviewer runs and questions asked.
- The orchestrator keeps its own run state (worktree delegation id, open rulings, round counts) in its todo list, so compaction does not lose it.

**Profile settings (`crates/agent/examples/confs/coder_team.toml`)**
- The orchestrator runs in `build` mode with a read-only tool list, instead of `plan` mode. Its tools already exclude every editing tool. The planned `enforce-agent-modes` change would refuse `accept_delegation_result` in plan mode and start delegates of a plan-mode session read-only.
- Context thresholds are lowered for the 1M-token models the profile pins:
  - orchestrator: warn 25%, compact 30%
  - coder: warn 15%, compact 25%
  - reviewer: warn 15%, compact 25%
  - arbiter: warn 30%, compact 40%
- `[agent.execution.prompt_cache] ttl_secs = 3600` for the orchestrator, which idles between delegations.
- The profile declares no hooks. The coder's and the reviewer's prompts tell them to edit with the edit tools and `ast-grep`, not with in-place shell edits.

**Runtime**
- `search_text` and `glob` refuse a `path` that is the filesystem root, unless it is the working directory. The home directory stays allowed.
- `[[delegates]]` entries accept `hooks`, with the same shape as `[agent.hooks]`. A delegate's sessions run its own hooks; a delegate without `hooks` runs none, as today.
- The `stop` hook input gains `last_assistant_message`: the text of the reply that ended the turn, or an empty string.

## Non-goals

- Status tools for the orchestrator (delegations, results, worktrees), waking the orchestrator when a delegation completes, and non-blocking questions with timeouts. These are runtime work for a later change.
- Worktree cleanup, an accept mode that keeps commits, and reconciling stale `running` delegations. These are planned in `retire-delegate-worktrees`.
- Context budgets in absolute tokens. The thresholds stay percentages, tuned for the models the profile pins.
- A resolved-reference checker (SCIP or rust-analyzer) as a tool. The profile names the project's own checker when the plan has one.
- Delegates inheriting the root's `[agent.hooks]`. Only a delegate's own `hooks` run.
- A desktop "ask for help" flow for questions. That is `add-elicitation-help-session`, which this change does not depend on.
- Changing the coder's model.
- Enforcing editing habits or the status line with hooks. The prompts carry these rules (design D5).

## Capabilities

### New Capabilities

- `coder-team-profile`: what the embedded `coder-team` profile provides and how its team behaves:
  - roster, modes, tools and thresholds;
  - reviewer verdicts, arbiter rulings and escalation to the user;
  - the deviation ledger format and limits;
  - the editing rules and the run status line.
- `search-tools`: what `search_text` and `glob` accept as the directory to search.
- `agent-hooks`: what hook command inputs carry. This change adds the `stop` input's `last_assistant_message`.

### Modified Capabilities

- `agent-configuration`: `[[delegates]]` entries accept `hooks`, and a delegate's sessions run those hooks.
- `agent-roster`: `querymt/agents/add` refuses `hooks`. Hooks run local commands, so a client must not be able to add them at runtime.

## Impact

**Packages**
- `querymt-agent-config`: `DelegateConfig` gains `hooks`.
- `querymt-agent-delegation`: member build reads it.
- `querymt-agent`: member installers add the hooks extension for a member with hooks; the embedded profile, its prompts and its tests.
- `querymt-agent-hooks`: stop input field, generated schemas.
- `querymt-agent-kernel`: the stop stage passes the final reply text.
- `querymt-agent-services`: `search_text` and `glob` refuse the filesystem root.
- No feature flags change.

**Config**
- New optional key `[[delegates]].hooks` (table, default: no hooks). Additive; an existing config loads unchanged.

**Hooks**
- `stop.command.input` gains the required field `last_assistant_message` (string). The generated schema fixtures change. Hooks that reject unknown input fields must accept it.
- **BREAKING** for such hooks.

**Profile behaviour (BREAKING for users of `coder-team`)**
- New `arbiter` delegate and new verdict and ruling lines.
- The orchestrator mode is now `build`.
- Lower context thresholds.

**Tools (BREAKING)**
- `search_text` and `glob` refuse a `path` that is the filesystem root, in every profile.

**No change to**
- Public Rust API beyond the new `DelegateConfig` field and `MemberBuildSpec::hooks` gaining a reader.
- ACP or provider wire shapes, the Extism contract, the session DB schema, Python bindings and typeshare types.

**Docs and changelog**
- `docs/docs/agent/configuration.md` (delegate `hooks`), `docs/docs/agent/hooks.md` (stop input, delegate hooks), `docs/docs/agent/profiles.md` and `docs/docs/agent/examples.md` (coder-team).
- A `CHANGELOG.md` Unreleased entry.

**Coordination**
- `enforce-agent-modes` changes plan mode; this change moves the orchestrator out of it.
- `retire-delegate-worktrees` changes acceptance and cleanup. The orchestrator prompt in this change names only what exists today; that change updates it when it lands.
