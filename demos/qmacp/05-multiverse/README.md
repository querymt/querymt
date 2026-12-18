# Demo 5: multiverse

Start with one failing word-wrap test, then fork the session just before its
second user turn. Three branches try different fixes to the same bug: split
words before packing lines, handle slices inside the loop, or use a generator.
The script runs the tests independently and compares the patches.

From the repository root, after [setup](../README.md):

```sh
demos/qmacp/05-multiverse/run.sh
MULTIVERSE_MODE=sequential demos/qmacp/05-multiverse/run.sh
QMACP_DEMO_AGENT=codex demos/qmacp/05-multiverse/run.sh
QMACP_DEMO_AGENT=qmt demos/qmacp/05-multiverse/run.sh
QMACP_DEMO_AGENT=opencode demos/qmacp/05-multiverse/run.sh
demos/qmacp/record.sh 05-multiverse
asciinema play target/qmacp-demos/05-multiverse.cast
```

Claude is the default. Each supported run uses two parent prompts and one
prompt per fork, bounded by `QMACP_DEMO_TIMEOUT`; recording reruns the demo.
Keep prior patches before rerunning: each invocation replaces the contents of
`target/qmacp-demos/05-multiverse/` (or its equivalent under `QMACP_DEMO_OUT`).

## Commands shown

`AGENT`, `WORKTREE`, `BRANCH_WT`, and the session and cursor variables stand
for the selected alias, lab worktrees, and values returned by qmacp.

```sh
qmacp --agent "@$AGENT" --permission reject-once prompt --new --cwd "$WORKTREE" - < reproduce.md
qmacp --agent "@$AGENT" --permission reject-once prompt --cwd "$WORKTREE" "$SESSION_ID" 'Reply OK without changing anything'
qmacp --agent "@$AGENT" inspect --cwd "$WORKTREE" "$SESSION_ID"
qmacp --agent "@$AGENT" fork "$SESSION_ID" --cursor "$CURSOR" --cwd "$BRANCH_WT"
qmacp --agent "@$AGENT" --permission allow-once prompt --cwd "$BRANCH_WT" "$FORK_SESSION_ID" - < "$APPROACH"
```

The cursor list shows the selected boundary without exposing opaque cursor
values. Claude and Codex mark the boundary before the second user message;
QueryMT marks it after the first assistant message. When no forkable cursor
is announced, the script omits `--cursor` to try a whole-session fork.
OpenCode 2.5.0 passed in this mode; it does not support forking at the specific
boundary shown for the other agents. The explicit `prompt --cwd` reopens the
fork with the selected worktree on the same connection. Permission
modes apply to approval requests; they are not a sandbox.

## Execution Modes

- **Parallel:** Claude and Codex passed the cross-worktree isolation probe.
  The script creates three worktrees and runs one forked prompt in each.
- **Sequential:** QueryMT's forks wrote to the original worktree in the
  isolation probe, so it never runs the branches in parallel. This mode is
  also used when isolation is unproven, `MULTIVERSE_MODE=sequential` is set,
  or the first cross-worktree fork fails. Each branch uses the original
  worktree; the script saves and scores its patch before restoring the fixture.

`PASS` requires three distinct new session IDs and a successful `done` for
all three prompts. The result table shows the test result, changed lines
(additions plus deletions), and reported tokens (`n/a` if unavailable). The
winner is the passing branch with the fewest changed lines, breaking ties by
branch name. If none pass, there is no winner. `scoreboard.json` and one
`.patch` per branch stay in the run output directory.
