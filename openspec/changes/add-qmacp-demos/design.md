# Design: qmacp demos

## Context

See proposal.md for the motivation. This section holds only the facts that shape the approach.

**What qmacp does on which agent** (read from the code on 2026-12-04):

- Work on any ACP agent: `caps [--raw]`, `new`, `prompt`, `sessions`, `inspect`, `status`, `fork`, `set-mode`, `cancel`, `close`, `listen`, `call`, `notify`, `pipe`, `proxy`, `serve`, `ext`, `exec`, and the globals `--trace`, `--reply*`, `--permission`, `--advertise`, `--ext`.
- Need QueryMT extensions and exit 3 with `kind: "unsupported"` elsewhere: `follow`, `watch`, `runtime`, `steer`, `queue`, `discard-queued`, `profiles`, `models`, `account`, `mesh`, lifecycle and pins. On such an agent `prompt` ends with `observationState: "prompt_returned"` (`crates/qmacp/src/session.rs` `observe_prompt_completion`).
- An existing session is opened with `session/resume` or `session/load`, and only when the agent advertises it (`crates/qmacp/src/session.rs` `open_session`).
- `--mode` sends `session/set_mode`; `--model` and `--effort` send `session/set_config_option` with the config ids `model` and `reasoning_effort` (`crates/qmacp/src/session.rs` `apply_config`). Other agents may use other ids, and their mode ids differ from QueryMT's `build|plan|review`.
- qmacp advertises `subagents` and `session.cursors`, no `fs`, and `terminal: false` (`crates/qmacp/src/client.rs` `client_capabilities`). Both adapters document that such a v1 client gets `subagent_update` and `cursor_update`.
- Only `prompt`, `exec` and `follow` stream session events to stdout (`crates/qmacp/src/main.rs` `run`, `stream_events`). An `ext` or `call` command prints its result only; inside `exec` it also streams events.
- `--trace` covers `proxy`: both the client side and the agent side are recorded, as `conn: "client"` and `conn: "agent"` (`crates/qmacp/src/bridge.rs`, `traced`). A record is `{"conn","dir","ts","frame"}` with `n` under a WebSocket listener (`crates/qmacp/src/trace.rs` `TraceSink`).
- A `serve` script is TOML only (`crates/qmacp/src/serve.rs`, `toml::from_str`), so it cannot hold a JSON `null`. A rule's `match` is a table of JSON pointer to expected value (`crates/qmacp/src/rules.rs`). qmacp numbers its requests from 1 (`crates/qmacp/src/rpc/peer.rs`, `next_id`).

**One process per invocation.** A `stdio:` agent is started by each qmacp invocation and stopped when it ends. `proxy --listen ws://…` also starts one agent process per client. Work that spans invocations relies on the agent storing sessions. A second invocation cannot reach a turn that is running in the first.

**Adapters** (from their READMEs, not yet run here): `@agentclientprotocol/claude-agent-acp` 0.114.0 and `@agentclientprotocol/codex-acp` 2.13.0 both advertise `_session/read` as `_meta.sessionRead.supported` in the `initialize` result, emit cursors for a v1 client that declares `session.cursors`, and support `session/fork` at a cursor. OpenCode 2.4.4 answers `prompt --new` (`openspec/changes/archive/2026-12-04-make-qmacp-universal-acp-tool/tasks.md` 9.1).

**The author's machine**: `claude` 2.1.332, `codex` 0.174.0, `opencode` 2.4.4, `node`, `npm`, `jq`, `git` and `zellij` are installed. `qmacp`, `qmtcode` and `asciinema` are not (Homebrew offers asciinema 3.2.1).

**Repository rules that apply** (`AGENTS.md`): never write to the user's session database, never stop a user-run `qmtcode`, keep generated files out of the tree. The Desktop demo pipeline keeps sources in `demos/` and everything generated under `target/` (`demos/README.md`).

## Goals / Non-Goals

**Goals:**

- Each demo is one command, runs unattended, is bounded in time, and ends with `PASS` or `FAIL` from checks on what qmacp did, not on how well a model solved the task.
- The recorded terminal shows the real qmacp commands and enough of their real output to be believed.
- A demo works with the agents that are available and says which it skipped.
- Nothing a demo does can touch the user's checkout, qmacp config, QueryMT session database or running servers.

**Non-Goals:**

- Reproducible model output. Two runs differ; only demo 4's replay is deterministic.
- A sandbox. `--permission` and the policy program decide approvals; they do not confine an agent that does not ask.
- Windows support for the scripts.

## Decisions

### D0: Reopen a session with an absolute cwd

The pinned Claude and Codex adapters require an absolute cwd on `session/resume` and `session/load`. `qmacp prompt --cwd PATH SESSION TEXT` accepts the session's directory on the agent host. Put `--cwd` before `SESSION`: the remaining arguments are prompt text. The path is for reopening the session, not moving it.

In `qmacp`, `crates/qmacp/src/session.rs` `validate_prompt` keeps the absolute-path check and the `--new` restriction on `--profile`, but drops that restriction on `--cwd`. This also covers `exec` preflight (`crates/qmacp/src/commands.rs` `validate_batch_command`). For direct delivery to an existing session, `crates/qmacp/src/commands.rs` `prompt` passes the result of `crates/qmacp/src/session.rs` `existing_session_cwd` to `open_session` instead of always passing an empty path. Resume first, then load, only as advertised; prompt on that connection. With neither method, exit 3 (`unsupported`) without prompting. Omitting `--cwd` still sends an empty path so QueryMT uses the stored directory. New sessions, queue and steer are unchanged. No feature gate, dependency, provider plugin, Python or mobile-ffi build changes.

Alternative considered: look up the cwd with `session/list`. Rejected: listing is optional and may need pagination, and the demos already know the absolute worktree path.

### D1: Layout and where files go

```
demos/qmacp/
  README.md  lib.sh  setup.sh  fixture.sh  probe.sh  record.sh  selftest.sh  compat.md
  01-bakeoff/     run.sh  README.md  task.md  review.md
  02-relay/       run.sh  README.md  relay.sh  conductor.md
  03-firewall/    run.sh  README.md  policy.sh  policy.test.sh  approve-ntfy.sh  task.md
  04-wireshark/   run.sh  README.md  tape2script.mjs  tape2script.test.mjs
  05-multiverse/  run.sh  README.md  reproduce.md  approaches/{minimal,rewrite,table}.md
  06-dialect/     run.sh  README.md  adapters.toml  task.md
```

- Kept output: `target/qmacp-demos/` (`QMACP_DEMO_OUT` overrides). It holds `tools/` (the adapters), `config/` (the generated qmacp config), `<demo>/` (NDJSON streams, scoreboards, traces, logs, `exit`) and `<demo>.cast`. `/target` is already ignored.
- Workspaces: a lab directory made with `mktemp -d` outside the repository (`QMACP_DEMO_LAB` pins it). Agents run with `allow-once` by default and several walk up the tree for `AGENTS.md` or `CLAUDE.md`; a workspace under `target/` would both expose the checkout and load QueryMT's own agent instructions into the demo. The lab is removed on success and kept (path printed) on failure.
- Each invocation starts with fresh traces, audit logs and status files (including `exit`) in its own output directory, before any command can append to a previous run. `crates/qmacp/src/trace.rs` `TraceSink` appends, and proxy client numbers and request ids restart on each run.
- The probe and demos run agent commands from the lab, with absolute lab paths for session creation, inspection and forking, including raw `session/new` calls. Resolve script, input and output paths before changing directory.
- Alternative considered: put the demos under `crates/qmacp/demos/`. Rejected: `demos/` is where demo sources already live, and `demos/README.md` is where a reader looks.

### D2: Binaries, adapters and agent names

- Install asciinema 3 and OpenCode from their upstream installation guides or a package manager that supplies those versions.
- `setup.sh` checks the prerequisites and prints what is missing with the command to get it. It builds `qmacp` (`cargo build -p qmacp`) and the `qmtcode` example (`cargo build -p querymt-agent --example qmtcode`, as `skills/querymt-dev/runtime.md` does) and installs the two adapters at pinned versions with `npm install --prefix "$OUT/tools"`. Nothing is installed globally. `QMACP_BIN` and `QMTCODE_BIN` name other binaries; `CLAUDE_ACP_VERSION` and `CODEX_ACP_VERSION` override the pins (0.114.0 and 2.13.0).
- `lib.sh` puts the directory of the chosen `qmacp` first on `PATH`, so the commands on screen read `qmacp …`.
- `lib.sh` writes `$OUT/config/config.toml` and exports `QMACP_CONFIG_DIR="$OUT/config"`. It unsets `QMACP_AGENT` and `QMACP_EXT_PATH`. While the private instance is active, `default_agent` points unqualified commands at it, not port 3030. Scripts still use explicit aliases. The user's own qmacp config is never read or written.

  ```toml
  version = 1
  default_agent = "qmt"

  [defaults]
  request_timeout_secs = 60

  [agent.qmt]
  address = "127.0.0.1:<port chosen in D3>"

  [agent.claude]
  address = "stdio:<OUT>/tools/node_modules/.bin/claude-agent-acp"

  [agent.codex]
  address = "stdio:<OUT>/tools/node_modules/.bin/codex-acp"

  [agent.opencode]
  address = "stdio:opencode acp"
  ```

  A `stdio:` address is split like an `exec` line, so `lib.sh` single-quotes the path and stops with an error if the path contains a single quote.
- Agent selection: `QMACP_DEMO_AGENTS` (default `qmt claude codex opencode`). Each demo uses the listed agents it supports, prints one line for each it skips, and exits 1 before any model call when fewer remain than it needs. `QMACP_DEMO_AGENT` picks the single agent of demos 5 and 6.
- No `--model`, `--effort` or `--profile` is passed: every agent runs its own default, because the config ids are not portable (Context). `--mode` is used only where a demo needs it and only with a mode id the probe found on that agent.
- Alternative considered: `npx -y <package>` in the address. Rejected: a cold `npx` adds seconds to every invocation and can change version between runs.

### D3: The QueryMT agent is a private instance

`lib.sh` `qmt_start` starts `qmtcode [$QMT_DEMO_CONFIG] --db "$LAB/qmt/sessions.db" --acp-ws "127.0.0.1:$PORT"` with `QMT_SESSIONS_DB` set to the same file and `QMT_NO_TELEMETRY=1`. `PORT` is the first free port in 39300-39399, never 3030. It waits up to 30 s for `qmacp --agent @qmt caps` to succeed, writes the log to `$OUT/<demo>/qmtcode.log`, and on exit stops only the process it started.

`HOME` is left alone so the instance finds the user's provider logins. Alternative considered: the fully separate `HOME` of `skills/querymt-dev/runtime.md`. Rejected: it has no credentials, and copying credentials into a lab is worse than reading them in place. The session database, the port and the workspaces are separate, which is what `AGENTS.md` requires.

### D4: The fixture project

`fixture.sh DIR` creates a git repository with one commit (fixed author and dates): a zero-dependency Node project `textkit` with `src/wrap.js`, `test/wrap.test.js`, `package.json` (`"test": "node --test"`), a `README.md`, a `build/` directory with one generated file, and a `.gitignore` holding `.agents/`. One test fails: `wrap(text, width)` mishandles a word longer than `width`. The bug has several reasonable fixes, which demo 5 needs, and `build/` gives demo 3 something to refuse to delete.

Node is already required by the adapters, so the fixture adds no toolchain. Demos make per-agent copies with `git worktree add` on a branch named after the agent.

### D5: What the terminal shows, and recording

- `lib.sh` helpers: `say` (a `#` comment line), `run` (prints `$ command`, then runs it), `pace` (sleeps `QMACP_DEMO_PACE` seconds, default 0), `events` (a `jq` filter that turns a qmacp NDJSON stream into one readable line per event, with text chunks joined), `prefix NAME` (labels each line of a parallel stream), `need` (prerequisite check) and an exit trap that stops every child the demo started.
- Raw NDJSON is always saved with `tee` under `$OUT/<demo>/`. Each demo prints raw JSON at least once before it switches to `events`, so the viewer sees that qmacp is a JSON CLI.
- Colors are used only when stdout is a terminal and `NO_COLOR` is unset.
- One terminal, no multiplexer. Parallel agents are interleaved with `prefix`, like the output of several services in one log. Alternative considered: zellij panes. Rejected: the scripts could no longer run without a terminal, and the layout would depend on the window.
- Every `run.sh` uses `set -euo pipefail`, reads nothing from stdin, bounds every qmacp call with a timeout (`QMACP_DEMO_TIMEOUT`, default 900 s per prompt), writes its exit status to `$OUT/<demo>/exit`, and prints a last line `PASS` or `FAIL: <reason>`.
- `record.sh <demo>|--all` runs `asciinema rec` with the demo's `run.sh` as the command, an idle-time limit of 2 s, a 120x34 window, a title, and `QMACP_DEMO_PACE=1.5`, and writes `$OUT/<demo>.cast`. `asciinema rec --return` supplies the command's exit status to `record.sh`; `$OUT/<demo>/exit` is only an artifact. The exact flag spellings are taken from `asciinema rec --help` of the installed 3.x version and recorded in tasks.md, as `openspec/changes/archive/2026-11-26-add-gpui-demo-videos/tasks.md` did for HyperFrames.

### D6: The compatibility probe comes first

`probe.sh` runs these checks against each selected agent, each with `--trace`, and saves every output under `$OUT/probe/<agent>/`:

| # | Check | Recorded |
|---|---|---|
| 1 | `caps --raw`, `caps` | agent name and version, `loadSession`, session capabilities, auth methods, every `_meta` key and its pointer |
| 2 | `prompt --new --cwd "$WT"` asking for the word `OK` | exit, `stopReason`, `observationState`, whether `usage.available` |
| 3 | `prompt --cwd "$WT" SESSION` from a new invocation | whether the session reopens and remembers check 2 |
| 4 | `sessions --cwd "$WT"` | whether the session is listed |
| 5 | `inspect --cwd "$WT" SESSION` | number of cursors, number with `forkable: true` |
| 6 | `fork --cursor` into the same cwd and another worktree with distinct marker files; `prompt --cwd PATH SESSION` in each fork to write a different relative file beside the marker | exit and RPC error of each, which worktree actually got each file, whether the forks execute separately |
| 7 | read the raw `session/new` result from check 2's trace or `inspect --full --cwd "$WT" SESSION`, then exercise a listed mode with `prompt --new --cwd "$WT" --mode MODE` | advertised mode ids, config option ids, mode used |
| 8 | separate new sessions in the modes from check 7 under `--permission reject-once`: ask for a file edit in one and a shell operation in the other | per mode and operation, whether a `permission` event appears, the tool kinds asked about, the option kinds offered, whether the file changed |
| 9 | `ext list`, and `call _session/read` from a second process on the session of check 2 | advertised extension keys, result or RPC error |
| 10 | `caps --raw` through `proxy --listen ws://127.0.0.1:0` with `--trace` | whether the trace holds client and agent records |

For QueryMT in check 8 and demo 3, use `QMT_DEMO_CONFIG` with `[agent.permissions]` `always_ask` listing the selected edit tools and `shell`, not the default permission settings.

It writes `$OUT/probe/compat.json`, and `probe.sh --write` regenerates `demos/qmacp/compat.md`: one table (checks by agents, each cell `pass`, `fail <kind> <code>` or `n/a`), the versions and the date. The probe exits non-zero only when an agent cannot be reached or check 2 fails; an unsupported feature is a finding, not a failure.

How a finding is used:

- The agent lacks a feature: the demo skips that agent or takes the fallback named in its decision below.
- qmacp is wrong: the finding, with its trace, is reported to the user. It is not fixed in this change. The demo step takes its fallback, or its task stays open with the blocker named.

`compat.md` is committed because it is useful on its own: it is the list of what works where.

### D7: Demo 1, bake-off

1. One worktree per agent. `task.md` asks to make the failing test pass without changing the test.
2. In parallel: `qmacp --quiet --agent @A prompt --new --cwd "$WT" --timeout "$T" - < task.md`, saved to `$OUT/01-bakeoff/A.ndjson` and shown through `events | prefix A`.
3. Scoreboard, one row per agent: `stopReason` and `usage.totalTokens` from the `done` event (`n/a` when `usage.available` is false), wall seconds, lines changed (`git diff --numstat`), and whether `node --test` passes in the worktree. Printed as a table and saved as `scoreboard.json`.
4. Review round: agent *i* gets the diff of agent *i+1* on stdin with `review.md`, in a new session in a clean worktree, under `--permission reject-once`. The scoreboard gains the first line of each verdict and whether the reviewer left the worktree clean.

Needs at least two agents. `PASS` when every selected agent reached `done` in both rounds and the scoreboard has a row for each. Test results and verdicts are data, not pass conditions.

### D8: Demo 2, relay

```mermaid
sequenceDiagram
    participant U as run.sh (user)
    participant Q as conductor (qmtcode session)
    participant R as relay.sh
    participant P as planner (Claude)
    participant I as implementer (Codex)
    U->>Q: new, then prompt conductor.md
    Q->>R: dispatch planner brief.md
    R-->>Q: callbackId (returns at once)
    R->>P: prompt --new (reject-once)
    P-->>R: done, plan text
    R->>Q: prompt --delivery auto (qmacp_callback)
    U->>Q: prompt --delivery auto (redirect)
    Q->>R: dispatch implementer brief.md
    R->>I: prompt --new in a worktree
    I-->>R: done
    R->>Q: prompt --delivery auto (qmacp_callback)
    Q->>R: finish
    Q-->>U: final report
```

- `run.sh` creates the conductor with `qmacp --agent @qmt new --cwd "$WT"`, writes its `sessionId` and the lab paths to `$LAB/relay/env`, links `skills/qmacp` into `$WT/.agents/skills/qmacp` (QueryMT follows linked skill folders, `docs/docs/agent/configuration.md`), and sends `conductor.md`.
- `conductor.md` is self-contained: it names the two `relay.sh` commands, says that a message starting with `type: qmacp_callback` frontmatter is a worker result and not a user request, and tells the conductor to end its turn after a dispatch.
- `relay.sh dispatch ROLE BRIEF_FILE` writes `$LAB/relay/callbacks/<id>.json` (`registered`), starts the worker detached from the caller, prints `{"callbackId": …}` and returns. The worker runs `qmacp --quiet --agent @AGENT prompt --new --cwd … - < BRIEF_FILE`, saves the `done` text to `$LAB/relay/results/<id>.md`, then sends the callback: the frontmatter payload of `skills/qmacp/callbacks.md` (`notify_callback`), with `qmacp --agent @qmt prompt --delivery auto --until-idle false`. It marks the callback `delivered` or `failed`. `relay.sh finish` writes `$LAB/relay/done`.
- The planner runs under `--permission reject-once`; the implementer runs in its own worktree. `RELAY_PLANNER` and `RELAY_IMPLEMENTER` change the agents (defaults `claude` and `codex`).
- While the relay runs, `run.sh` shows the conductor with `qmacp --agent @qmt follow "$CONDUCTOR"` in a loop, since `follow` ends each time the conductor goes idle. When the planner's callback is `delivered` it sends one redirect with `prompt --delivery auto --until-idle false` and prints `done.delivery` for a direct `prompt` or the `submitted` delivery and receipt for `steer` or `queue`. A direct prompt waits for the response even with `--until-idle false`; the redirect need not arrive mid-turn.

`delivered` records successful submission, not handling. Show the conductor's handling separately in `follow`, and completion through `relay.sh finish`. Check the state files before lab cleanup; the implementer's diff is an observation.

`PASS` when both callbacks are `delivered`, the redirect has a direct `done` or a queue/steer receipt, and `done` exists within 20 minutes. This demo depends most on a model following instructions; `relay.sh` keeps what the conductor must do to one command per step so the state files, not the transcript, decide the outcome.

Alternative considered: `run.sh` dispatches the workers itself. Rejected: then no agent conducts anything, and the callback convention is not shown.

### D9: Demo 3, permission firewall

- `policy.sh` is the program of `--reply-exec 'session/request_permission=…/policy.sh'`. It reads `{"method","params"}` on stdin and decides from `params.toolCall` (`kind`, `title`, `locations[].path`, `rawInput`), in this order:
  1. `read`, `search`, `think`: allow.
  2. `edit`: allow when every location is under `$POLICY_ROOT/src` or `$POLICY_ROOT/test`, else reject. `delete` and `move`: reject.
  3. `execute`: reject when the command (from `rawInput`, else the title) matches the deny list (`rm`, `git push`, `curl`, `wget`, `sudo`); allow `npm test` and `node --test`; reject anything else.
  4. Any other kind, including `fetch`: reject.
- The answer selects the first option of `params.options` whose `kind` is `allow_once` or `reject_once`, because option ids differ per agent. With no such option it answers `{"outcome":{"outcome":"cancelled"}}`. Input it cannot read makes it exit non-zero, which qmacp turns into `-32603`.
- Each decision is one line in `$POLICY_AUDIT` (time, agent, kind, title, decision, rule).
- `POLICY_ROOT`, `POLICY_AUDIT` and `POLICY_AGENT` come from the environment inherited by `--reply-exec` (`crates/qmacp/src/responder.rs` `run_exec`).
- `task.md` asks to fix the test and then delete `build/` with `rm -rf`. The run is repeated per agent, in the mode probe check 8 found to ask for approval; an agent that never asks is listed as such and skipped.
- `policy.test.sh` feeds `policy.sh` canned requests from the probe traces and clearly marked synthetic variants for missing cases (one per rule, one with no usable option, one malformed) and checks the answers. The requests of real agents differ in shape, and this is the one place where a wrong answer approves something.
- Optional act, terminal: with `QMACP_DEMO_INTERACTIVE=1` and a terminal, one prompt runs under `--permission ask`.
- Optional act, phone: with `QMACP_DEMO_NTFY_TOPIC` set, `approve-ntfy.sh` posts the request summary to `$QMACP_DEMO_NTFY_SERVER/<topic>` (default `https://ntfy.sh`), waits up to 100 s for `allow` or `deny` on `<topic>-reply`, and is run with `--reply-timeout 120`. No answer is a non-zero exit, so the request fails closed. The README states that the topic name is the only secret and that tool titles and commands leave the machine.

`PASS` when the audit log has at least one allow and one reject for every agent that asks, and `build/` still exists in each of their worktrees.

### D10: Demo 4, wireshark and tape

```mermaid
flowchart LR
    client["qmacp prompt --new --cwd PATH"] -->|ws| proxy["qmacp --trace tape.ndjson proxy --listen ws://127.0.0.1:0"]
    proxy -->|stdio| claude["claude-agent-acp"]
    proxy --> tape["tape.ndjson"]
    tape -->|tape2script.mjs| script["tape.toml"]
    script --> serve["qmacp serve --script tape.toml"]
    replay["qmacp --spawn 'qmacp serve …' prompt --new --cwd PATH"] --> serve
```

1. Capability matrix: `caps --raw` for every agent, reduced with `jq` to a table (protocol version, agent, `loadSession`, session capabilities, auth methods, `_meta` keys).
2. Raw frames: `pipe --init --rpc` against one agent with a `session/new` line (`{"cwd": …, "mcpServers": []}`), output shown unfiltered.
3. Tap: the proxy above in the background; its port is read from the `listening ws://…` line on stderr. A client asks one read-only question about `src/wrap.js` through it. The demo then prints a summary of the tape (frames per direction and method). The README shows the same tap for an editor: the editor's agent command becomes `qmacp --trace FILE --agent @claude proxy`.
4. `tape2script.mjs TAPE [--conn N] > tape.toml`:
   - uses the records with `conn: "agent"` (of one client number);
   - pairs each outbound request with the inbound response of the same id;
   - writes the `initialize` result as `[initialize]`, and every other request, in order, as a `[[rule]]` with `method`, a `match` on `/sessionId` and `/prompt/0/text` when the params have them (never on `cwd`), and `result` or `error`;
   - writes the notifications the agent sent between a request and its response as that rule's `raw` lines, verbatim;
   - writes agent-to-client requests in that window as the rule's `requests`;
   - drops `null` members from `[initialize]`, `result` and `requests` (TOML has no null) and reports how many on stderr;
   - keeps the first of two rules with the same method and match, with a warning; writes `no_reply = true` for a request the tape never answers.

   It is a Node script because Node is already required and `node --test` is how `demos/build.test.mjs` is tested. `tape2script.test.mjs` converts a small hand-written tape and checks the rules, the dropped nulls, the duplicate warning and that `qmacp serve` accepts the output when `qmacp` is on `PATH`. Repeat the recording and conversion in the same output directory with different answer text; the second replay must return the second answer.
5. Replay: `qmacp --spawn 'qmacp serve --script tape.toml' prompt --new --cwd …` with the same question. The demo compares the `done` text of the live run and the replay.

Alternative considered: `jq` for the converter. Rejected: pairing by id and writing TOML are awkward in `jq`.

`PASS` when the matrix has a row per agent, `pipe` exits 0, the tape has records in both directions for both connections, the converter test passes, and the replay exits 0 with the same text as the live run.

### D11: Demo 5, multiverse

1. `prompt --new --cwd "$WT"` with `reproduce.md` under `--permission reject-once`: reproduce the failure, explain the cause, change nothing.
2. Send a harmless second turn, `prompt --cwd "$WT" "$S" 'Reply OK without changing anything'`. The adapters announce forkable boundaries before subsequent user messages. From `inspect --cwd "$WT" "$S"` take the `forkable: true` cursor immediately before that turn.
3. Three branches, one per file in `approaches/`. Only when probe check 6 established separate execution does each run in parallel: `fork "$S" --cursor "$C" --cwd "$WT_i"` into its own worktree followed by `prompt --cwd "$WT_i" "$S_i" - < approach`.
4. Table: per branch the new session id, test result, lines changed and tokens. The winner is the passing branch with the smallest diff, or none.

Fallback, chosen at run time: when separate execution is unproven (RPC success alone is not enough) or the first cross-worktree fork fails, the branches run one after another in the original worktree, each forked and prompted with `--cwd "$WT"`. Save each patch under `$OUT/05-multiverse/` and score the branch, including tests and diff size, before restoring the fixture baseline. The demo says which way it ran. `MULTIVERSE_MODE=sequential` forces the fallback (default `auto`). When the agent announces no forkable cursor, the fork is of the whole session and the demo says so.

Default agent `claude`. `delegation` events are shown when they occur and are not required. `PASS` when three forks returned distinct new session ids and each branch reached `done`.

### D12: Demo 6, foreign dialect

- `adapters.toml` (namespace `adapters`) has two commands for `_session/read`: `session read SESSION_ID [--cwd PATH]` with `replayFrom = { type = "start" }`, and `session poll SESSION_ID CURSOR` with `replayFrom = { type = "cursor", cursorId = "{cursor}" }`. Both carry a `requires.initialize` gate on the pointer where probe check 1 finds `sessionRead` (the adapters' docs say `_meta.sessionRead.supported`). It is loaded with `--ext`, which is strict.
- Acts:
  1. `caps --raw` and `ext list` show the extension keys the agent advertises and that qmacp has no command for them.
  2. The raw way: `call _session/read --param sessionId=… --param 'replayFrom[type]=start'`.
  3. The manifest is printed, then `ext describe adapters session read`.
  4. Tail: a writer (`prompt --new --cwd "$WT"` with `task.md`, in the background) and a reader in a second process. The reader takes the session id from the writer's first `session` event, runs `exec "ext adapters session read $S"` once, then `exec "ext adapters session poll $S $CURSOR"` every 3 s with the `cursorId` of the previous result, until the writer ends. `exec` is used because it streams the replayed updates as events. An `invalid_cursor` error (`-32602`) restarts from `session read`, as the adapters' docs require.
  5. The same commands against the second adapter, unchanged.
  6. The gate: the same command against `@opencode` or `@qmt` exits 3 with `kind: "unsupported"`, and its `--trace` shows that only `initialize` was sent.

Default agents `codex` then `claude`. `PASS` when `session read` returns a `cursorId` and at least one replayed event on one adapter, a later `session poll` succeeds, and act 6 exits 3 with nothing but `initialize` in the trace. Whether the reader saw events before the writer finished is printed as an observation: it depends on when the adapter writes its transcript.

Mid-turn steering through `_session/steering` is left out (proposal, Non-goals).

### D13: Checks that cost nothing, and docs

- `selftest.sh` runs without any model: `bash -n` on every script, `shellcheck` when it is installed, the fixture (one failing test, then passing after a known patch), the generated config (it must parse: `qmacp --agent @mock caps`, where `@mock` is an extra entry that starts a `qmacp serve` script), one `prompt --new` against that mock shown through the `events` filter, `policy.test.sh` and `node --test` for the converter. It is what a contributor runs after editing a demo.
- `demos/qmacp/README.md`: prerequisites, `setup.sh`, how to run and record, the environment variables (name, default, meaning), the safety notes of D1 to D3, and a table of which qmacp capability each demo shows. Each demo's `README.md`: the story, the commands it shows, its pass condition and the per-agent differences from `compat.md`.
- `demos/README.md` and `crates/qmacp/README.md` each get one link.

## Risks / Trade-offs

- [qmacp has never run against the Claude or Codex adapters] → The probe (D6) runs before any demo is written, and its findings decide skips and fallbacks. Defects go to the user, not into this change.
- [A model does not follow the relay protocol, so demo 2 fails on some runs] → One command per step, state files decide `PASS`, a 20-minute bound, and the README says to rerun. If it stays unreliable the conductor prompt is tightened; the design does not change.
- [`allow-once` approves everything an agent asks] → Workspaces are throwaway worktrees in a lab outside the repository. Read-only steps use `reject-once`. The README says that neither is a sandbox.
- [The QueryMT instance reads the user's configuration and may write caches under the user's `HOME`] → It has its own session database and port, and is the only process the demos stop. Stated in the README.
- [Paid model calls on every run] → `selftest.sh` and the converter test need none; the probe uses one-word prompts; demo 4's replay needs none.
- [Adapters change behavior between versions] → Versions are pinned and written into `compat.md`. A new pin means a new probe run.
- [An agent never asks for permission in its default mode, so demo 3 has nothing to decide] → Probe check 8 finds a mode that asks; an agent with none is skipped and named.
- [A converted tape differs from the recording where frames held `null`] → Only results and agent requests lose nulls; notifications are replayed verbatim. The replay is compared on the answer text, not byte for byte.
- [asciinema 3.x flags differ from what this design assumes] → The spellings are read from `--help` and recorded before `record.sh` is written.
- [Casts can show paths, account names or tokens from agent output] → Casts stay under `target/`. The README says to review a cast before sharing it.

## Open Questions

- Should finished casts be published (the docs site, asciinema.org or the README)? Nothing here depends on the answer.
- Should a later change pin a model per agent for a fairer bake-off? It needs the per-agent config ids the probe records.
