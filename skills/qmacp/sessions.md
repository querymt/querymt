# Session management

Use this reference to discover real IDs, select a session, inspect/configure it,
and manage titles, lifecycle, or pins. Commands require a running `qmtcode --acp-ws`;
see [CLI setup](cli.md) for endpoints, permissions, and output handling.

## Discover capabilities, profiles, and models

```sh
qmacp --quiet caps
qmacp --quiet profiles
qmacp --quiet models
qmacp --quiet models --query '<term>' --provider '<provider>'
qmacp --quiet models --refresh
qmacp --quiet account                       # plan, usage limits, credits per provider
qmacp --quiet account --provider codex --refresh
```

Do not invent profile, model, or node IDs. Use `mesh nodes` and `models --node`
for the copies available on a node. `local` is the connected ACP server. Exact
peer IDs win over unique case-sensitive labels. `models --usage` associates
provider accounts and peer quotas with the right copies. A model selection
automatically refreshes the catalog and checks the exact model and selected node.
`account` answers are cached for 60 s on the server; `--refresh` asks the
providers again. Each entry has `status` `ok`, `unsupported`, `unauthenticated`
or `error`; only `ok` carries `account`.
`caps.querymt == null` means ACP initialize succeeded but QueryMT extension
capability discovery did not.

## Create or find a session

```sh
qmacp --quiet new --cwd "$PWD" --profile '<profile>' --mode build --model '<model-id>' --effort high
qmacp --quiet sessions --cwd "$PWD" --limit 20
qmacp --quiet sessions --cwd "$PWD" --all
qmacp --quiet sessions --cwd "$PWD" --resolution open --archive excluded
qmacp --quiet find --cwd "$PWD" --query '<title-or-id-fragment>' --phase idle --limit 50
qmacp --quiet find --cwd "$PWD" --resolution resolved --archive only
```

`new` creates only. Prefer `prompt --new` when the next step is a prompt; see
[live control](control.md). Keep the returned `sessionId`. If `find` returns
multiple matches, inspect or ask rather than picking by list order. For early
creation receipts, opt in to `new --stream`; see [CLI output](cli.md#output).

`find` reports `pagesScanned`, `truncated`, `pageCapReached`, and `stopReason`
(`exhausted|limit|page_cap`). A truncated empty result is not exhaustive.
Summaries retain full backend `runtime` observation/activity metadata. Missing
phase stays null; unknown/unavailable or unobserved status never becomes idle.
`find --phase idle` matches only usable self-idle observations, even when managed
dependency activity remains live. It does not test task or descendant completion.

## Inspect and configure

Use the selected session's ID as `SESSION_ID` and run from its workspace:

```sh
qmacp --quiet status --cwd "$PWD" "$SESSION_ID"
qmacp --quiet runtime "$SESSION_ID"
qmacp --quiet inspect --cwd "$PWD" --messages 20 --tools false "$SESSION_ID"
qmacp --quiet inspect --cwd "$PWD" --full "$SESSION_ID"
qmacp --quiet set-mode "$SESSION_ID" plan      # build|plan|review
qmacp --quiet set-model "$SESSION_ID" '<model-id>'
qmacp --quiet set-effort "$SESSION_ID" high    # auto|low|medium|high|max
```

`status` is mode/model/profile/effort; `runtime` is phase/queue/steerability.
Compact `inspect` includes `delegations` from the snapshot's `subagentUpdates` (the
latest `subagent_update` of each child), separate from dispatch `tools`, using the
same records as live `delegation` events (`childSessionId`, `title`, `state`
`running`/`idle`, `stage`, ...). It also lists `cursors`, the cursors the load
replayed (see [fork at a cursor](#fork-at-a-cursor)).
`inspect --tools` defaults true; `--tools false` hides only tools, not delegations.
Snapshot records are point observations: a `running` child in a snapshot may have
ended since, and an `idle` child does not prove its OS processes exited.
`--full` dumps the raw snapshot (large). Do not treat earlier output as current
state; query again before acting. Require exit 0 and JSON `ok: true` for changes.

## Fork at a cursor

```sh
qmacp --quiet inspect --cwd "$PWD" "$SESSION_ID"      # "cursors": [...]
qmacp --quiet fork "$SESSION_ID" --cursor "$CURSOR_ID" --cwd "$PWD"
qmacp --quiet fork "$SESSION_ID" --cwd "$PWD"          # whole session
```

The agent announces a cursor after each user message, agent message, thought, tool
call and compaction. qmacp reports them as `cursor` events (`follow`, `prompt`) and
lists those received during `inspect`'s load in its `cursors`. Ids are opaque: use
only ids the agent announced for this session. Only cursors with `forkable: true`
(after a user or agent message) can be forked; the fork keeps the history through
that message and returns `{"ok": true, "sessionId": <new>, "forkedFrom", "cursorId"}`.
The agent rejects an unknown, foreign or non-forkable cursor; the command exits 3
and its error carries the agent's code (`-32602`). Nothing is created then. A
windowed or older agent may announce no cursors; `fork` without `--cursor` forks
the whole session.

## Rename or reset a session title

```sh
qmacp --quiet set-title "$SESSION_ID" 'Build investigation'
qmacp --quiet set-title "$SESSION_ID" --reset
```

Supply exactly one of a title or `--reset`. This works for local sessions when
`caps` lists `querymt/session/setTitle`. Connect to the owner to rename a remote
session. Read `title` and `updatedAt` from the successful response: a reset clears
the saved name and returns the default title, or `null` if there is none.

## Lifecycle and pins

```sh
qmacp --quiet get-lifecycle "$SESSION_ID"
qmacp --quiet set-lifecycle "$SESSION_ID" --resolved true
qmacp --quiet set-lifecycle "$SESSION_ID" --resolved false --archived true
qmacp --quiet pin "$SESSION_ID"
qmacp --quiet unpin "$SESSION_ID"
qmacp --quiet sessions --pinned
qmacp --quiet find --query 'build' --pinned=false
```

`set-lifecycle` takes explicit desired values, not toggles. At least one of
`--resolved` or `--archived` is required; omitted fields stay unchanged.
`sessions` and `find` accept `--resolution any|open|resolved`,
`--archive any|excluded|only`, and `--pinned` (equivalent to `--pinned=true`) or
`--pinned=false`. Omitted dimensions preserve legacy requests; filters go to the
server for every page.

`caps` reports `features.session_lifecycle`, `features.session_pins`, and supported
methods. Unsupported operations/filters fail rather than inventing state.
Session summaries preserve available `_meta.querymt.lifecycle` and
`_meta.querymt.pin` data, omitting each when unavailable.
