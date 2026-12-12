# Proposal: Add qmacp demos

## Why

`make-qmacp-universal-acp-tool` turned qmacp from a QueryMT session client into a tool for any ACP agent, but nothing shows that. Its README and skill use `my-agent --acp` placeholders, the only agent other than QueryMT it has been run against is OpenCode (`openspec/changes/archive/2026-12-04-make-qmacp-universal-acp-tool/tasks.md` 9.1), and the existing `demos/` folder films QueryMT Desktop only. A reader cannot see qmacp drive Claude or Codex, or see several agents work together at the ACP level.

Six runnable demos, each recorded as a terminal cast, show the capabilities on real agents: QueryMT (`qmtcode --acp-ws`), Claude (`@agentclientprotocol/claude-agent-acp`), Codex (`@agentclientprotocol/codex-acp`) and OpenCode (`opencode acp`). Running them is also the first live check of qmacp against the Claude and Codex adapters.

The Claude and Codex adapters require an absolute cwd to reopen a session. `qmacp prompt SESSION` sends an empty cwd and rejects `--cwd`, so a fresh invocation cannot prompt a fork in demo 5.

## What Changes

- Accept `qmacp prompt --cwd PATH SESSION TEXT` to reopen an existing session with an absolute cwd and prompt it on the same connection. Omitting `--cwd` keeps QueryMT's stored-cwd behavior.
- Add `demos/qmacp/`: shared shell helpers, a fixture project generator, a compatibility probe, a recorder, and one folder per demo with a `run.sh` and a `README.md`.
- Add a compatibility probe that runs the commands the demos need against each agent and writes the findings to `demos/qmacp/compat.md` (agent, adapter version, date, per-command result). The demos are written against what the probe finds.
- Add six demos:
  1. **Bake-off**: one task sent in parallel to four agents, each in its own git worktree, and a scoreboard (stop reason, tokens, wall time, diff size, test result). A second round has each agent review a neighbour's diff with write approval refused.
  2. **Relay**: a QueryMT session conducts Claude (planner) and Codex (implementer). Each worker reports back through the callback convention of `skills/qmacp/callbacks.md`, and the user sends a redirect whose delivery (`prompt`, `steer` or `queue`) is shown.
  3. **Permission firewall**: one policy program, attached with `--reply-exec`, answers every tool permission request of every agent the same way and writes an audit log. Optional acts ask on the terminal (`--permission ask`) and ask on a phone through ntfy.
  4. **Wireshark and tape**: a capability matrix from `caps --raw`, hand-written frames with `pipe --init --rpc`, a traced `proxy` between a client and Claude, and a script that turns the trace into a `qmacp serve` script so the same conversation replays with no model.
  5. **Multiverse**: one session reproduces a bug, then is forked at a cursor into three branches that each try a different fix. The best passing branch wins.
  6. **Foreign dialect**: a short manifest (two commands) gives qmacp typed commands for the adapters' `_session/read` extension, used to tail a session that another process is writing. The same manifest runs on Claude and Codex and is refused cleanly on agents without the extension.
- Add `demos/qmacp/record.sh`, which records a demo's `run.sh` with asciinema into `target/qmacp-demos/<demo>.cast`.
- Add `demos/qmacp/04-wireshark/tape2script.mjs` (trace to `qmacp serve` script) with a `node --test` test. It is the only new Node program in this change.
- Link the demos from `demos/README.md` and `crates/qmacp/README.md`.

Assumption recorded: the user asked for five use-cases and then picked "Foreign dialect" from the alternates without naming one to drop, so this change has six. Dropping one removes its folder and its task group only.

## Non-goals

- No Rust change beyond `prompt --cwd` for existing sessions in qmacp. No change to qmcp, qmtcode, config keys, ACP payload shapes or public Rust APIs. Any other qmacp defect the probe finds is reported and fixed in its own change; this change adapts or blocks the affected demo step.
- No `qmacp serve --replay` or other built-in trace replay. The converter stays a demo script.
- No HyperFrames film, title cards or captions, and no change to the Desktop film pipeline (`demos/film.sh`, `demos/clips/`, `demos/shared/`).
- No committed casts and no upload to asciinema.org. Casts are generated under `target/`.
- No CI job that runs the demos: they need logins, paid model calls and the network.
- No mid-turn steering of Claude or Codex. A stdio agent is one process per qmacp invocation, so a second invocation cannot reach a running turn.
- No demo of qmcp in front of a non-QueryMT agent (the "MCP to ACP bridge" alternate).

## Capabilities

### New Capabilities

None.

### Modified Capabilities

- `qmacp-cli-contract`: `prompt` accepts an absolute `--cwd` when reopening an existing session.

## Impact

- Cargo packages: `qmacp` (crates/qmacp) changes its `prompt` CLI and tests. No feature flag's code changes. The `qmtcode` example of `querymt-agent` is built and used as it is.
- Public Rust API, TOML/JSON config, hooks, middleware, ACP and provider wire shapes, the Extism plugin contract, the session DB schema, Python bindings and typeshare types: unchanged.
- New files: `demos/qmacp/**` (Bash, one Node script and its test, TOML manifest, Markdown). Edited files: `crates/qmacp/src/`, `crates/qmacp/tests/`, `crates/qmacp/README.md` and `skills/qmacp/` for the prompt change; `demos/README.md` and `crates/qmacp/README.md` get one link each.
- Tools needed to run the demos (not Cargo dependencies): Bash, git, jq, Node 22 or newer with npm, asciinema 3.x for recording, the two adapter packages at pinned versions (installed under `target/`, not globally), and the `opencode` CLI. Each agent needs its own login, and the runs make paid model calls.
- The user's environment: demos never write to the user's qmacp config, session database or checkout. They use a generated qmacp config directory, their own `qmtcode` instance with its own database and port, and fixture workspaces outside the repository.
