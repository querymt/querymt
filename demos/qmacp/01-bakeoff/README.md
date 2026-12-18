# Demo 1: the ACP bake-off

Four agents fix the same failing `textkit` word-wrap test in separate git
worktrees. Then each reviews the next agent's patch, wrapping from the last
agent to the first, from a new session in a clean worktree. The point is to
compare what the same qmacp commands can observe across agents, not to pick a
winning model.

From the repository root, after [setup and the probe](../README.md):

```sh
export QMACP_DEMO_AGENTS='qmt claude codex opencode'
demos/qmacp/01-bakeoff/run.sh
demos/qmacp/record.sh 01-bakeoff
asciinema play target/qmacp-demos/01-bakeoff.cast
```

Keep only agents that passed check 2 in [the compatibility probe](../compat.md).
At least two are required. The recorder reruns both rounds and writes a cast;
review it for personal information before sharing.

## Commands shown

The script applies a wall-clock timeout around each command and interleaves
agent-labelled streams. The two prompt forms are:

```sh
qmacp --quiet --agent "@$agent" --trace "$out.trace.ndjson" \
  prompt --new --cwd "$cwd" --timeout "$T" - < task.md
qmacp --quiet --agent "@$agent" --trace "$out.trace.ndjson" \
  --permission reject-once prompt --new --cwd "$cwd" --timeout "$T" - < "$review_input"
```

`review_input` is `review.md` plus the next agent's
`git diff --no-ext-diff --binary HEAD`. The script saves unfiltered qmacp events,
prints one raw `done` event and uses `git diff --no-ext-diff --numstat HEAD`,
`node --test` and `git status --porcelain` to produce the terminal table and
`target/qmacp-demos/01-bakeoff/scoreboard.json`.
Token counts come from each fix turn's `done` event (`n/a` if unavailable).
The review column shows the first nonblank line of each review's captured
assistant text, which may contain a preamble.

`PASS` means all selected agents produced `done` in both rounds and each has a
scoreboard row. Passing tests, the size of the patch, the verdict and whether
the review worktree stayed clean are observations, not pass conditions.
Permissions are not a sandbox.

## What differs by agent

- QueryMT uses `codex/gpt-5.6-luna` from the default registry and waits for the
  private session to reach `idle`. The other three report `prompt_returned`.
- The pinned Claude 0.114.0 and Codex 2.13.0 npm adapters use the owner's logins;
  OpenCode 2.5.0 ran without a login. None gets a qmacp model or mode override.
- The probe saw approval requests from QueryMT's configured edit and shell
  tools and Claude in manual mode. Codex and OpenCode did not ask for approval
  in the modes probed. The review round refuses any one-time approvals that
  are requested and checks actual worktree cleanliness separately.
