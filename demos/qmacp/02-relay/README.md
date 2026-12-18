# Demo 2: relay

A private QueryMT session acts as conductor. It dispatches a read-only Claude
planner and ends its turn. The planner's callback brings the result back to
that same session. The user then redirects the task to documentation only;
the conductor dispatches a Codex implementer in a separate worktree. The
implementer's callback prompts the conductor to finish.

```mermaid
sequenceDiagram
    participant U as run.sh (user)
    participant Q as conductor (qmtcode session)
    participant R as relay.sh
    participant P as planner (Claude)
    participant I as implementer (Codex)
    U->>Q: new, then prompt conductor.md
    Q->>R: dispatch planner planner.md
    R-->>Q: callbackId (returns at once)
    R->>P: prompt --new (reject-once)
    P-->>R: done, plan text
    R->>Q: prompt --delivery auto (qmacp_callback)
    U->>Q: prompt --delivery auto (redirect)
    Q->>R: dispatch implementer implementer.md
    R->>I: prompt --new in a worktree
    I-->>R: done
    R->>Q: prompt --delivery auto (qmacp_callback)
    Q->>R: finish
    Q-->>U: final report
```

Run from the repository root after [setup](../README.md) with a QueryMT
Codex login and both adapter logins:

```sh
demos/qmacp/02-relay/run.sh
demos/qmacp/record.sh 02-relay
asciinema play target/qmacp-demos/02-relay.cast
```

The defaults are `RELAY_PLANNER=claude` and `RELAY_IMPLEMENTER=codex`.
Recording repeats the live calls. The demo has a 20-minute overall bound;
`QMACP_DEMO_TIMEOUT` bounds individual prompts. It does not retry an uncertain
submission.

## Commands and evidence

From the conductor worktree, the conductor executes:

```sh
./relay.sh dispatch planner planner.md
./relay.sh dispatch implementer implementer.md
./relay.sh finish
```

Dispatch registers a callback before it starts a detached worker. `prompt --new
--cwd WORKTREE` is the same qmacp command for any compatible ACP worker: the
planner uses `--permission reject-once`, and the implementer may edit its own
worktree. These permission modes are not a sandbox.

The private QueryMT conductor uses `qmacp --agent @qmt new --cwd WORKTREE`, a
`qmacp --agent @qmt follow SESSION_ID` loop, and `qmacp --agent @qmt prompt
--delivery auto --until-idle false SESSION_ID -` for callbacks and the redirect.
QueryMT's runtime observation lets `auto` choose an idle prompt, a steer, or a
queue submission. The demo prints the actual delivery; a `done` for `prompt`
is not a mid-turn redirect. See the [callback convention](../../../skills/qmacp/callbacks.md)
for the frontmatter sent over stdin. It is not authenticated metadata.

The display separates dispatch, callback submission, the conductor's handling
seen in `follow`, and the `finish` marker. `PASS` requires both registration
records marked `delivered`, a terminal `done` or submission receipt for the
redirect, and `finish` within the deadline. The implementer's diffstat is an
observation, not a pass condition. The terminal does not print model output,
local paths or authentication diagnostics. Keep raw logs private.
