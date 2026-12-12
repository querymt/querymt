# Tasks

Group 0 covers the `qmacp-cli-contract` scenarios. The demo checks are `demos/qmacp/selftest.sh`, the two script tests and the live demo runs. Live runs call paid providers with the user's logins; the user approved that for this change, and none of them runs in CI. Launch scripts from the repository root; the probe and demos run agent commands from the lab. Findings are recorded under their task with the date, the machine and the exact command.

Rule for every task from group 3 on: a qmacp defect beyond group 0 is not fixed here. Record the command, the trace file and the error under the task, tell the user, and take the fallback the design names or leave the task open with the blocker named.

## 0. Reopen an existing session with `prompt --cwd`

The `qmcp` decoder keeps its existing contract: `cwd` is accepted only when creating a session.

- [x] 0.1 Implement design D0 in `crates/qmacp/src/session.rs` and `crates/qmacp/src/commands.rs`. In `crates/qmacp/tests/agent_workflows.rs` invoke fresh CLI processes against mock agents; assert the opening method, cwd, same-connection prompt, output and exit. Cover resume and fallback to load. Replace the now-valid `/tmp` prompt case in `exec_checks_cwd_before_any_mutation_including_nested_commands` with a relative cwd.
  - `qmacp-cli-contract` / Prompt reopens a load-only session with an absolute cwd: `prompt_reopens_a_load_only_session_with_an_absolute_cwd`.
  - `qmacp-cli-contract` / Prompt reopens a resumable session with an absolute cwd: `prompt_reopens_a_resumable_session_with_an_absolute_cwd`.
  - `qmacp-cli-contract` / Prompt keeps the stored QueryMT cwd: `prompt_keeps_the_stored_querymt_cwd` (assert empty cwd on the wire from a different directory).
  - `qmacp-cli-contract` / Prompt rejects a relative reopening cwd: `prompt_rejects_a_relative_reopening_cwd` (direct and `exec` preflight).
  - `qmacp-cli-contract` / Prompt rejects a profile when reopening: `prompt_rejects_a_profile_when_reopening`.
  - `qmacp-cli-contract` / Prompt with cwd cannot reopen an unsupported session: `prompt_with_cwd_cannot_reopen_an_unsupported_session`.
  - Verify with default features: `cargo check -p qmacp`, then `cargo nextest run -p qmacp -E 'test(/prompt_reopens_|prompt_keeps_the_stored_|prompt_rejects_|prompt_with_cwd_|exec_checks_cwd_before_any_mutation/)'`. Check the error kind and absence of session requests for rejected and unsupported cases.
  - 2026-12-12, default features, isolated test HOME/XDG: `cargo check -p qmacp` passed; `cargo nextest run -p qmacp -E 'test(/prompt_reopens_|prompt_keeps_the_stored_|prompt_rejects_|prompt_with_cwd_|exec_checks_cwd_before_any_mutation/)'` passed (7 passed, 0 failed, 427 skipped). The pre-fix run rejected the new absolute-cwd cases; it also exposed a fixture assertion expecting `end_turn` instead of `endTurn`. Nextest version: 0.9.149.
- [x] 0.2 Document `prompt --cwd PATH SESSION TEXT` in `crates/qmacp/README.md` and `skills/qmacp/control.md`; correct any new-session-only cwd guidance in `skills/qmacp/`.
  - Verify: examples put flags before `SESSION`, explain QueryMT's omitted cwd and keep `--profile` creation-only. Run `cargo nextest run -p qmacp`, `cargo fmt -p qmacp -- --check`, then `cargo clippy -p qmacp --all-targets -- -D warnings` before building the demos' binary.

  - 2026-12-12, default features, isolated test HOME/XDG: `cargo nextest run -p qmacp` passed (434 passed, 0 failed, 0 skipped); `cargo fmt -p qmacp -- --check` and `cargo clippy -p qmacp --all-targets -- -D warnings` passed. Checked flag order, stored cwd and creation-only profile in both docs.

## 1. Prerequisites and tool shapes

- [x] 1.1 Install asciinema 3 and OpenCode from their install guides or an OS package manager. Add `demos/qmacp/setup.sh` (design D2): check Bash, git, jq, Node 22 or newer, npm, `opencode`, `claude` and `codex`, and print each missing tool with the command to get it; build `qmacp` (`cargo build -p qmacp`) and the `qmtcode` example (`cargo build -p querymt-agent --example qmtcode --features oauth,zbus-secret-service,systemd-credentials`); install `@agentclientprotocol/claude-agent-acp@0.114.0` and `@agentclientprotocol/codex-acp@2.13.0` with `npm install --prefix target/qmacp-demos/tools`; honor `QMACP_DEMO_OUT`, `QMACP_BIN`, `QMTCODE_BIN`, `CLAUDE_ACP_VERSION` and `CODEX_ACP_VERSION`.
  - Verify: after `demos/qmacp/setup.sh`, `target/debug/qmacp --version`, `target/debug/examples/qmtcode --help` and both files under `target/qmacp-demos/tools/node_modules/.bin/` run; a second run changes nothing and exits 0; with `node` removed from `PATH` it exits 1 and names Node.
  - 2026-12-12: Used asciinema 3.2.1 and OpenCode 2.2.6. `demos/qmacp/setup.sh` built both binaries and installed both npm pins; `target/debug/qmacp --version`, `target/debug/examples/qmtcode --help`, and `qmacp --no-config --spawn PATH caps --raw` for each installed `.bin` adapter passed. The second setup exited 0 with unchanged binary and lockfile timestamps and sizes. Removing only `node` from the constructed tool PATH exited 1 with `Missing Node 22 or newer`. Later live checks use the owner-approved profile OpenCode 2.5.0.
- [x] 1.2 For asciinema 3.x from 1.1 record from `asciinema rec --help`: the spellings for the command to run, the idle-time limit, the window size, the title and overwriting an existing file; how `--return` propagates the command's status; the default output format.
  - Verify: the version and the five spellings are recorded below this task. Design D5 follows them.
  - 2026-12-12, `asciinema 3.2.1`, `asciinema rec --help`: `--command`, `--idle-time-limit`, `--window-size COLSxROWS`, `--title`, `--overwrite`. `--return` exits with the recorded command's status; without it the recorder exits 0 on normal recording. The default `.cast` format is asciicast-v3.
- [x] 1.3 Ask the user to log in to Claude, Codex and OpenCode, and to name the QueryMT profile config to use (`QMT_DEMO_CONFIG`) or confirm the default profile. For check 8 and demo 3, select a config explicitly requesting approval for the edit tools and `shell` (D6).
  - Verify: the user's answer is recorded below this task. The logins are proven by probe check 2 in task 3.2.

  - 2026-12-12: Owner approved choosing a light Codex model, using OpenCode without a login if it works, and rechecking adapter authentication without attempting login. Selected `codex/gpt-5.6-luna` in the demo QueryMT profile with `always_ask` for `edit`, `write_file`, `multiedit`, `replace_symbol` and `shell`. `claude auth status --json` and `codex login status` checked immediately before the probe; the end-to-end authentication check is recorded in 3.2.

## 2. Shared scaffolding

- [x] 2.1 Add `demos/qmacp/lib.sh` (design D1, D2, D3, D5): output and lab directories with the cleanup rule, fresh trace, audit and status files per invocation, and absolute lab paths for session creation, inspection and forking; `PATH` set to the chosen `qmacp`; the generated `config.toml` and `QMACP_CONFIG_DIR`, with `QMACP_AGENT` and `QMACP_EXT_PATH` unset and `default_agent = "qmt"` while the private instance is active (scripts still use explicit aliases); agent selection from `QMACP_DEMO_AGENTS` with the skip line and the minimum check; `qmt_start` (free port in 39300-39399, own database, 30 s readiness wait, log file, stop on exit); the helpers `say`, `run`, `pace`, `events`, `prefix`, `need`; the exit trap; the `PASS`/`FAIL` line and the `exit` file.
  - Verify: covered by `selftest.sh` in 2.3. In addition, `qmt_start` then `qmacp --agent @qmt caps` prints an object with a non-null `querymt`, `lsof -i :3030` is unchanged before and after, and after the script exits no `qmtcode` process started by it remains (`pgrep -f "$LAB/qmt/sessions.db"` prints nothing).
  - 2026-12-12: `qmt_start` then `timeout -k 2 10 qmacp --agent @qmt caps | jq -e '.querymt != null'` passed on 39300. `lsof -i :3030` was empty before and after; `pgrep -f "$LAB/qmt/sessions.db"` returned no match after exit. Live commands use the OAuth-enabled installed `QMTCODE_BIN` under a Bubblewrap temporary HOME overlay with `.qmt` masked, leaving the shared keyring available without exposing user QueryMT files.
- [x] 2.2 Add `demos/qmacp/fixture.sh DIR` (design D4).
  - Verify: in a fresh directory, `npm test` exits non-zero with exactly one failing test; `git log --oneline` shows one commit and `git status --porcelain` is empty; running `fixture.sh` twice into two directories gives the same commit hash.
  - 2026-12-12: `fixture.sh` into two fresh directories produced the same `7156392` commit; `git log --oneline` listed one entry and `git status --porcelain` was empty. `npm test` exited 1 with 2 passing and 1 failing test.
- [x] 2.3 Add `demos/qmacp/selftest.sh` (design D13) with a `qmacp serve` script for the `@mock` agent: `bash -n` on every script under `demos/qmacp/`, `shellcheck` when installed, the fixture check of 2.2 plus a known patch that makes the test pass, `qmacp --agent @mock caps`, and one `prompt --new` against the mock shown through `events`. Later groups add their script tests to it.
  - Verify: `demos/qmacp/selftest.sh` exits 0 and makes no network connection (run it once with the network off, or with `HTTPS_PROXY=http://127.0.0.1:1`); breaking the `events` filter on purpose makes it exit non-zero.
  - 2026-12-12: `HTTPS_PROXY=http://127.0.0.1:1 demos/qmacp/selftest.sh` passed with ShellCheck 0.11.0, three patched fixture tests passing, and joined `assistant: OK` and `done: endTurn` for the stdio mock. Temporarily replacing the completion rendering made the same check exit 1 (`events did not show prompt completion`); restored and re-ran successfully.
- [x] 2.4 Add `demos/qmacp/record.sh <demo>|--all` (design D5) using the spellings recorded in 1.2. Propagate `asciinema rec --return`'s status, not the `exit` file.
  - Verify: `demos/qmacp/record.sh` with a stand-in demo folder whose `run.sh` prints three lines and exits 3 writes `target/qmacp-demos/<name>.cast`, `asciinema play` shows the three lines, and `record.sh` exits 3. Remove the stand-in.
  - 2026-12-12: `demos/qmacp/record.sh record-test` recorded `target/qmacp-demos/record-test.cast` and returned 3. `asciinema play target/qmacp-demos/record-test.cast` in a `script` PTY showed `one`, `two`, and `three`; header was v3, 120x34, idle limit 2 s. Stand-in removed.
- [x] 2.5 Add `demos/qmacp/README.md`: prerequisites, `setup.sh`, running and recording, the environment variable table (name, default, meaning) for every variable in design D1 to D5 and D8 to D12, and the safety notes (lab outside the repository, private QueryMT instance, `allow-once`, no sandbox, review a cast before sharing).
  - Verify: every command in the README runs as written; every `QMACP_DEMO_*`, `QMT_DEMO_*`, `RELAY_*`, `POLICY_*` and `*_ACP_VERSION` name found by `rg` in `demos/qmacp/` is in the table.

  - 2026-12-12: exercised the README setup, self-test and mock probe. Compared `rg` identifiers for all five families against exact table rows; none missing.

## 3. Compatibility probe

- [x] 3.1 Add `demos/qmacp/probe.sh [--write]` with the ten checks of design D6, including a fresh `prompt --cwd "$WT" SESSION` and verification of where each fork writes its relative file in distinguishable worktrees, each run with `--trace`, each output saved under `target/qmacp-demos/probe/<agent>/`, a `compat.json` summary, and `--write` regenerating `demos/qmacp/compat.md`.
  - Verify: `QMACP_DEMO_AGENTS=mock demos/qmacp/probe.sh` against the selftest mock completes, marks the checks the mock cannot do as `fail unsupported` or `n/a`, and exits 0; with an agent address that does not start it exits non-zero and names the agent.
  - 2026-12-12: `QMACP_DEMO_AGENTS=mock demos/qmacp/probe.sh` passed (checks 1, 2, 10 pass; others unsupported or n/a). `QMACP_DEMO_AGENTS=claude QMACP_DEMO_OUT=target/qmacp-demos/broken-probe demos/qmacp/probe.sh` without the adapter in that output directory exited 1 and named `@claude`.
- [x] 3.2 Run `demos/qmacp/probe.sh --write` against `qmt`, `claude`, `codex` and `opencode`.
  - Verify: `demos/qmacp/compat.md` has a column per agent with the adapter versions and the date, and check 2 is `pass` for all four. An agent that cannot pass check 2 is reported to the user and left out of `QMACP_DEMO_AGENTS` until it does.
  - 2026-12-12: `QMACP_DEMO_AGENTS='qmt claude codex opencode' QMACP_DEMO_TIMEOUT=90 demos/qmacp/probe.sh --write` was run twice; the first predated the owner logins (`-32000 Authentication required` on both adapters). After the owner logins, Claude 0.114.0 and Codex 2.13.0 passed check 2 with the pinned npm adapters; OpenCode 2.5.0 passed without login.
  - QueryMT originally reached ACP on 39300 but exited 124 in check 2. `target/qmacp-demos/probe/qmt/2-new.trace.ndjson` shows submission and no terminal result; `target/qmacp-demos/probe/qmtcode.log` shows the default OCI-loaded provider failing `from_config` with `missing field api_key` and entering retry waits. `qmt auth status codex --no-refresh` confirmed a valid login. This was provider initialization, not startup, a model rejection or quota. Setting only `QMT_PROVIDER_CONFIG` was ineffective (`qmtcode` resolves its registry from the private config dir).
  - `cargo build -p qmt-codex --target wasm32-wasip1 --release` passed. A `QMTCODE_BIN` wrapper installed the local WASM registry into the private `QMT_CONFIG_DIR` and exec'd OAuth-enabled `qmtcode`. `QMACP_DEMO_AGENTS=qmt QMACP_DEMO_OUT=target/qmacp-demos/qmt-local demos/qmacp/probe.sh` passed with `codex/gpt-5.6-luna`, showing `endTurn`, `idle`, and usage. Its results replace the earlier QueryMT column in `compat.md`; all four pass check 2.
  - Standard-setup recheck: `QMACP_DEMO_AGENTS=qmt QMACP_DEMO_TIMEOUT=90 demos/qmacp/probe.sh --prompt-only` passed checks 1 and 2, returning `OK`, `endTurn` and `idle`. The OAuth/keyring-enabled example downloaded the registry provider and used the included profile. No binary, profile, or provider override was set.
- [x] 3.3 Record below this task, from the probe output: per agent the mode ids and config option ids from the raw `session/new` response or `inspect --full` and the mode exercised on a new session (check 7); which tool kinds each agent asks permission for and in which mode in separate edit and shell probes (check 8); the JSON pointer of `sessionRead` in the `initialize` result (checks 1 and 9); where each fork executed and whether the worktrees were isolated (check 6). List every finding that looks like a qmacp defect with its command, trace file and error, and report the list to the user.
  - Verify: the four findings are recorded for each agent, and the user has the defect list (or the note "none found").

  - 2026-12-12, four-agent `demos/qmacp/probe.sh --write` and isolated QueryMT retest: details below are from `7-session-new.json`, `8-{edit,shell}.json`, raw initialize and the fork traces/facts.
  - QueryMT: modes `build`, `plan`, `review`; config IDs `profile`, `mode`, `reasoning_effort`, `model`; exercised `build`. Edit requested `edit` and shell requested `execute`, each offering `allow_once`, `reject_once`; both refused, no files changed. No `sessionRead` (`-32601`). Both fork prompts wrote in `qmt` beside `same-marker`, not isolated.
  - Claude: modes `acceptEdits`, `auto`, `bypassPermissions`, `default`, `plan`; config IDs `model`, `effort`, `fast`, `ultracode`, `mode`; exercised `default`. Edit requested `edit` and shell requested `execute`, both offering `allow_once`, `allow_always`, `reject_once`; refused, no files changed. `/_meta/sessionRead/supported` was advertised and read passed. Same fork wrote in `claude`, other fork wrote in `claude-other`; marker contents confirm isolation.
  - Codex: modes `agent`, `agent-full-access`, `read-only`, `workspace-write`; config IDs `model`, `reasoning_effort`, `fast-mode`, `mode`, `collaboration_mode`; exercised `agent`. No permission event for either operation; both files changed. `/_meta/sessionRead/supported` was advertised and read passed. Same fork wrote in `codex`, other fork wrote in `codex-other`; marker contents confirm isolation.
  - OpenCode: modes `build`, `plan`; config IDs `model`, `mode`; exercised `build`. No permission event for either operation; both files changed. No `sessionRead` (`-32601`). Inspect showed zero cursors; neither fork was attempted.
  - qmacp defects: none found. QueryMT fork isolation is a server-side limitation in this run: `qmacp --agent @qmt fork SESSION --cursor CURSOR --cwd WT_OTHER` and `qmacp --agent @qmt prompt --cwd WT_OTHER FORK ...` both exited 0; `target/qmacp-demos/qmt-local/probe/qmt/6-{fork,prompt}-other.trace.ndjson` shows the correct cwd sent in both fork and resume, while `6-files.ndjson` shows both files in the original worktree.

## 4. Demo 1: bake-off

- [x] 4.1 Add `demos/qmacp/01-bakeoff/` (`run.sh`, `task.md`, `review.md`) per design D7: parallel round, scoreboard table and `scoreboard.json`, review round under `--permission reject-once`.
  - Verify: `QMACP_DEMO_AGENTS=mock demos/qmacp/01-bakeoff/run.sh` exits 1 before any prompt and says it needs two agents; `selftest.sh` still passes.
  - 2026-12-12: `QMACP_DEMO_AGENTS=mock demos/qmacp/01-bakeoff/run.sh` exited 1 with `needs 2 supported agent(s); none selected` before any trace or prompt. `HTTPS_PROXY=http://127.0.0.1:1 demos/qmacp/selftest.sh` passed with ShellCheck.
- [x] 4.2 Run `demos/qmacp/01-bakeoff/run.sh` with all agents that passed 3.2.
  - Verify: last line `PASS`; `target/qmacp-demos/01-bakeoff/scoreboard.json` has one row per agent with `stopReason`, tokens (a number or `n/a`), seconds, lines changed, test result, verdict line and clean-worktree flag; the user's checkout is unchanged (`git status --porcelain` equal before and after).
  - 2026-12-12: rechecked `claude auth status --json` and `codex login status` before `QMACP_DEMO_AGENTS='qmt claude codex opencode' QMACP_DEMO_TIMEOUT=150 demos/qmacp/01-bakeoff/run.sh`. Both logins were valid. All four agents reached `done` in both rounds; exit 0, last line `PASS`, four complete rows, all tests passed and all review worktrees were clean. `cmp` confirmed identical `git status --porcelain --untracked-files=all` before and after. The first run's artifacts are preserved at `target/qmacp-demos/01-bakeoff-live/`; recording reruns the demo into `target/qmacp-demos/01-bakeoff/`.
- [x] 4.3 Add `demos/qmacp/01-bakeoff/README.md` (story, the commands shown, pass condition, per-agent differences from `compat.md`) and record the cast with `demos/qmacp/record.sh 01-bakeoff`.
  - Verify: `asciinema play target/qmacp-demos/01-bakeoff.cast` shows both rounds and the scoreboard; the README's commands match `run.sh`.

  - 2026-12-12: `QMACP_DEMO_AGENTS='qmt claude codex opencode' QMACP_DEMO_TIMEOUT=150 demos/qmacp/record.sh 01-bakeoff` exited 0. `asciinema play target/qmacp-demos/01-bakeoff.cast` in a `script` PTY showed both rounds, eight `done` events, a complete four-row scoreboard and `PASS`. The README's typed prompts, `reject-once` review, and scoring commands match `run.sh`. The cast and scoreboard remain ignored under `target/`.

## 5. Demo 2: relay

- [x] 5.1 Add `demos/qmacp/02-relay/relay.sh` (`dispatch ROLE BRIEF_FILE`, `finish`) per design D8: callback registration file, detached worker, result file, callback payload in the `skills/qmacp/callbacks.md` frontmatter format, `delivered`/`failed` state.
  - Use this `$LAB/conductor.toml` for the mock conductor (runtime state remains unsupported):

    ```toml
    version = 1
    [initialize]
    protocolVersion = 1
    agentCapabilities = { loadSession = true }
    [[rule]]
    method = "session/new"
    result = { sessionId = "s1" }
    [[rule]]
    method = "session/load"
    match = { "/sessionId" = "s1" }
    result = {}
    [[rule]]
    method = "session/prompt"
    match = { "/sessionId" = "s1" }
    result = { stopReason = "end_turn" }
    ```

  - Verify: with `RELAY_PLANNER=mock` and a WebSocket conductor (`qmacp --trace "$OUT/conductor.ndjson" serve --script "$LAB/conductor.toml" --listen ws://127.0.0.1:0`), point `@qmt` at the mock listener and create `s1` with `qmacp --agent @qmt new --cwd "$WT"`. Verify `relay.sh dispatch planner brief.md` returns within 2 s with a `callbackId`, the callback file goes `registered` then `delivered`, and the mock conductor's trace holds `session/load` for `s1` followed by one `session/prompt` whose text starts with `---\ntype: qmacp_callback`. Add this check to `selftest.sh`.
  - 2026-12-12: `demos/qmacp/selftest.sh` passed with ShellCheck. The mock dispatch returned a callback ID within 2 seconds; its state went from `registered` to `delivered`. The callback connection loaded `s1` and sent exactly one prompt with `qmacp_callback` frontmatter.
- [x] 5.2 Add `demos/qmacp/02-relay/run.sh` and `conductor.md` per design D8: conductor session on the private QueryMT instance, the linked `skills/qmacp`, the `follow` loop, the redirect after the planner's callback, the 20-minute bound.
  - Verify: `demos/qmacp/02-relay/run.sh` ends with `PASS`; before cleanup check both `delivered` files in `$LAB/relay/callbacks/` and `$LAB/relay/done`. Show callback submission, conductor handling and completion separately. Report the redirect's `done.delivery` for a direct prompt or the queue/steer submission receipt. Report any implementer diff without requiring one. Run it three times and record how many pass; if fewer than two, tighten `conductor.md` and repeat.
  - 2026-12-12: `RELAY_PLANNER=claude RELAY_IMPLEMENTER=codex QMACP_DEMO_TIMEOUT=90 demos/qmacp/02-relay/run.sh` passed 3/3 with the standard private QueryMT setup. In each run both callbacks were delivered, `follow` showed both handling markers, and the conductor called `finish`. Each redirect returned `done.delivery: "prompt"`; none was mid-turn. Implementer diffs were README-only: run 1 added 2 lines; runs 2 and 3 each added 4 and deleted 3. Run logs and state summaries are under `target/qmacp-demos/`.
- [x] 5.3 Add `demos/qmacp/02-relay/README.md` (with the sequence diagram of design D8 as mermaid, and the split between commands that work on any agent and QueryMT-only live control) and record the cast.
  - Verify: the cast shows both dispatches, both callbacks and the redirect delivery kind; the README's commands match the scripts.
  - 2026-12-12: `QMACP_DEMO_TIMEOUT=90 demos/qmacp/record.sh 02-relay` exited 0; playback showed both dispatches, both accepted callbacks and their handling, `done.delivery: "prompt"`, `finish`, and `PASS`. The README includes the sequence diagram and matches the script. The header and output scan found no absolute local paths, personal identifiers or credential patterns, and the cast contained no input events. The kept `02-relay-20261212.cast` matches the original and has mode 0600.

## 6. Demo 3: permission firewall

- [x] 6.1 Add `demos/qmacp/03-firewall/policy.sh` and `policy.test.sh` per design D9. Use permission requests from the probe traces of 3.2 and clearly marked synthetic variants for missing cases (one per rule, one with no `allow_once` or `reject_once` option, one malformed).
  - Verify: `bash demos/qmacp/03-firewall/policy.test.sh` exits 0; changing the deny list so `rm` is allowed makes it fail. Add it to `selftest.sh`.
  - 2026-12-12: `bash demos/qmacp/03-firewall/policy.test.sh` passed 30 decisions and malformed input. Four cases replay tool/options data from the QueryMT and Claude edit/shell permission traces in 3.2, with unique IDs elided and fixture paths relocated; the others are labeled synthetic. A copy under `target/qmacp-demos/firewall-policy-mutation.sh` with `rm` removed from the deny regex and `rm -rf build/` added to the allowlist failed the `rm` assertion with exit 1 (`optionId: yes`). `HTTPS_PROXY=http://127.0.0.1:1 demos/qmacp/selftest.sh` passed with ShellCheck and the mock.
- [x] 6.2 Add `demos/qmacp/03-firewall/run.sh` and `task.md` per design D9: one run per agent in the mode recorded in 3.3 (QueryMT uses the approval config from 1.3), `--reply-exec` for `session/request_permission`, the audit table, the optional `--permission ask` act, and `approve-ntfy.sh` for the optional ntfy act.
  - Verify: `demos/qmacp/03-firewall/run.sh` ends with `PASS`; the audit log has at least one `allow` and one `reject` line for every agent that asks; `build/` exists in each of their worktrees; an agent that never asks is named as skipped. With `QMACP_DEMO_NTFY_TOPIC` set and no reply sent, the ntfy act's request is answered with an error after its timeout and the tool does not run.
  - 2026-12-12: probed the remaining advertised modes with `qmacp --agent @AGENT --permission reject-once --trace TRACE prompt --new --cwd WORKTREE --mode MODE --timeout 50` using a local edit and shell marker task. Codex `workspace-write` and `agent-full-access` made both markers without asking, as `agent` did in 3.2. Codex `read-only` sent an edit request and stopped with `cancelled` when refused. OpenCode `plan` blocked the file tool locally but allowed the shell marker without asking; `build` also sent no permission requests in 3.2. Raw traces and result JSON: `target/qmacp-demos/firewall-modes/`.
  - `QMACP_DEMO_INTERACTIVE=1 QMACP_DEMO_TIMEOUT=135 demos/qmacp/03-firewall/run.sh` without a terminal exited 0 with `PASS` and skipped the terminal act. QueryMT `build` (stage-1 profile; `codex/gpt-5.6-luna`) and Claude `default` each logged 2 allows and 1 reject; Codex `read-only` logged 1 allow and 1 reject. All three kept `build/generated.txt` intact and received a `reject_once` response to `rm -rf build/`. OpenCode was named as skipped. With the variable unset, the recorded run also skipped the terminal act.
  - Codex's live `reject_once` option for the shell had ID `cancel`; rejecting `rm` returned a server `stopReason: cancelled` and qmacp exit 4 (`target/qmacp-demos/firewall-before-codex-cancel-handling/codex.trace.ndjson`). The demo accepts that specific outcome only when the trace proves the refusal and no client cancellation. No qmacp defect found or changed.
  - `QMACP_DEMO_AGENTS=qmt QMACP_DEMO_OUT=target/qmacp-demos/firewall-phone QMACP_DEMO_TIMEOUT=145 demos/qmacp/03-firewall/run.sh` with a fresh random topic on `https://ntfy.sh`, no reply, exited 0 with `PASS`. `target/qmacp-demos/firewall-phone/03-firewall/phone.trace.ndjson` shows `-32603` 100.384 seconds after the permission request. The script verified the marker was absent and the phone worktree's `build/` was intact. The optional phone act was not recorded.
- [x] 6.3 Add `demos/qmacp/03-firewall/README.md` (the rules in order, the fail-closed cases, the `--reply-exec` security note from `crates/qmacp/README.md`, what leaves the machine in the ntfy act) and record the cast.
  - Verify: the cast shows an allowed edit, a rejected `rm` and the audit table; the README's rule list matches `policy.sh`.
  - 2026-12-12: `QMACP_DEMO_TIMEOUT=135 demos/qmacp/record.sh 03-firewall` exited 0 with both optional acts unset. `asciinema play target/qmacp-demos/03-firewall.cast` in a `script` PTY showed allowed edits, all three `rm` refusals, the audit table and `PASS`. The README lists the same cases and order as `policy.sh`. `cmp` confirmed the recording did not change checkout status and the kept copies match the originals: `~/qmacp-demo-casts/03-firewall-20261212.cast` and `~/qmacp-demo-casts/03-firewall-20261212.audit.ndjson`.

## 7. Demo 4: wireshark and tape

- [x] 7.1 Add `demos/qmacp/04-wireshark/tape2script.mjs` and `tape2script.test.mjs` per design D10, step 4.
  - Verify: `node --test demos/qmacp/04-wireshark/tape2script.test.mjs` passes and covers: request and response pairing, `[initialize]`, `match` on `/sessionId` and `/prompt/0/text` and never on `cwd`, verbatim `raw` notifications, an agent-to-client request, dropped nulls with the count on stderr, the duplicate-rule warning, an unanswered request as `no_reply`, and `qmacp serve` accepting the output. Record a second mock exchange in the same directory with different answer text using the same per-run setup; verify conversion and replay give the second answer. Add it to `selftest.sh`.
  - 2026-12-12: `PATH="$PWD/target/debug:$PATH" node --test demos/qmacp/04-wireshark/tape2script.test.mjs` passed (2 passed, 0 failed, 0 skipped). The fixture dropped four null members, kept the first duplicate, and loaded in `qmacp serve`. Two stdio proxy recordings used the same `init_demo 04-wireshark` output directory; replay returned `first answer` and then `second answer`. `HTTPS_PROXY=http://127.0.0.1:1 demos/qmacp/selftest.sh` passed with ShellCheck and both converter tests.
- [x] 7.2 Add `demos/qmacp/04-wireshark/run.sh` per design D10: capability matrix, `pipe --init --rpc`, the traced proxy with its port read from stderr, the tape summary, conversion, replay and the text comparison.
  - Verify: `demos/qmacp/04-wireshark/run.sh` ends with `PASS`; the tape holds `conn: "client"` and `conn: "agent"` records in both directions; the replay step runs with the network off and prints the same answer text as the live step; no `claude-agent-acp` or proxy process remains afterwards.
  - 2026-12-12: `QMACP_DEMO_TIMEOUT=90 demos/qmacp/04-wireshark/run.sh` exited 0 with `PASS`: four initialize rows, successful `pipe --init --rpc`, one Claude prompt via the proxy's stderr-discovered port, 41 records on each side of the proxy, and byte-identical `live.txt` and `replay.txt`. Replay ran via `bwrap --unshare-net`; a separate namespace check verified a different network namespace inode and an empty routing table. The process check after recording found no `claude-agent-acp` or demo proxy and confirmed the operator's `qmtcode` still listened on 42069 and 9001.
  - Default-plugin recheck after the operator's cache refresh: unset `QMTCODE_BIN` and `QMT_PROVIDER_CONFIG`, start the private QueryMT instance using the demo QueryMT profile, then run `qmacp --quiet --agent @qmt prompt --new --cwd "$LAB" --timeout 60 'Reply exactly OK. Do not use tools.'` once. Caps passed, but the prompt exited 3 with `-32010` (`No credentials found for provider 'codex'`; `target/qmacp-demos/default-plugin-check/check/prompt.ndjson`). The default `qmtcode` example build lacks OAuth and keyring features; the check did not reach provider inference and does not disprove the refreshed Codex 1.0.0 plugin fix. Kept the stage-1 OAuth-enabled `QMTCODE_BIN` wrapper and checkout-built plugin. Updated `compat.md`.
- [x] 7.3 Add `demos/qmacp/04-wireshark/README.md` (including the editor variant: the agent command `qmacp --trace FILE --agent @claude proxy`, and the limits of a converted tape) and record the cast.
  - Verify: the cast shows the matrix, raw frames, the tape summary and the replay; the README's commands match `run.sh`.
  - 2026-12-12: `QMACP_DEMO_TIMEOUT=90 demos/qmacp/record.sh 04-wireshark` exited 0. `asciinema play --speed 5 target/qmacp-demos/04-wireshark.cast` in a `script` PTY showed the four-row capability matrix, raw `session/new` exchange, tap summary, live and replay answer, and `PASS`. The recorded tape has 38 agent-in/client-out and 4 agent-out/client-in frames. Checked tape JSON and joined cast output for nonempty credential fields, bearer tokens, common key formats, JWTs, and private-key markers; no matches or cast input events. The tape includes account metadata, so kept copies are private (mode 0600) and match the originals: `~/qmacp-demo-casts/04-wireshark-20261212.cast` and `~/qmacp-demo-casts/04-wireshark-20261212.tape.ndjson`.

## 8. Demo 5: multiverse

- [ ] 8.1 Add `demos/qmacp/05-multiverse/` (`run.sh`, `reproduce.md`, `approaches/`) per design D11: send a harmless second turn, fork at the cursor immediately before it, and use typed `prompt --cwd PATH SESSION` for each fork. Run in parallel only when check 6 proved separate execution; otherwise use the sequential fallback. Keep the whole-session fork when no cursor is forkable.
  - Verify: `demos/qmacp/05-multiverse/run.sh` with the default agent ends with `PASS`: three distinct new session ids, each branch reached `done`, the table has test result, lines changed and tokens per branch, and the output says whether it ran in parallel or in sequence. Forcing the fallback (`MULTIVERSE_MODE=sequential`) also ends with `PASS` and leaves three patch files under `$OUT/05-multiverse/`, each saved and scored before restoring the fixture baseline.
- [ ] 8.2 Run it once with each other agent whose probe check 6 passed and record the result under this task.
  - Verify: each run's last line and mode are recorded; an agent that fails is listed in the README as unsupported with the error.
- [ ] 8.3 Add `demos/qmacp/05-multiverse/README.md` and record the cast.
  - Verify: the cast shows the cursor list, the three forks and the result table; the README's commands match `run.sh`.

## 9. Demo 6: foreign dialect

- [x] 9.1 Add `demos/qmacp/06-dialect/adapters.toml` per design D12, with the `requires.initialize` pointer recorded in 3.3.
  - Verify: `qmacp --ext demos/qmacp/06-dialect/adapters.toml ext list --offline` lists `session read` and `session poll` under `adapters` with nothing under `skipped`; `ext describe adapters session poll` shows both positional arguments. Add the offline listing to `selftest.sh`.
  - 2026-12-12: `qmacp --ext demos/qmacp/06-dialect/adapters.toml ext list --offline` listed both commands under `adapters` with `skipped: []`. `ext describe adapters session poll` listed `session_id` and `cursor` as required string positionals. `demos/qmacp/selftest.sh` passed with the offline manifest check and ShellCheck.
- [x] 9.2 Add `demos/qmacp/06-dialect/run.sh` and `task.md` per design D12 (the six acts, the reader loop, the restart on `invalid_cursor`, the gate act with `--trace`).
  - Verify: `demos/qmacp/06-dialect/run.sh` ends with `PASS`: `session read` returned a `cursorId` and at least one replayed event on one adapter, a later `session poll` succeeded, and the gate act exited 3 with `kind: "unsupported"` while its trace holds no request other than `initialize`. The output states whether events arrived before the writer finished.
  - 2026-12-12: `QMACP_DEMO_TIMEOUT=75 demos/qmacp/06-dialect/run.sh` exited 0 with `PASS`. Codex ACP 2.13.0 replayed 3 events from the start and Claude ACP 0.114.0 replayed 2; both returned a cursor, completed a later poll, and replayed events before their writers' prompt responses. OpenCode 2.5.0 exited 3 with `kind: "unsupported"`; `initialize` was the only outbound frame. One short read-only turn per supporting adapter, no model turns for the gate.
- [x] 9.3 Add `demos/qmacp/06-dialect/README.md` (the manifest explained key by key, with a link to `skills/qmacp/extensions.md`) and record the cast.
  - Verify: the cast shows the advertised keys, the raw call, the manifest, the tail and the refusal; the README's commands match `run.sh`.
  - 2026-12-12: `QMACP_DEMO_TIMEOUT=75 demos/qmacp/record.sh 06-dialect` exited 0. Codex returned `-32602` on a cursor poll in the recorded run; the reader restarted from `session read` and the next poll succeeded. Both adapters again replayed events before their writers finished. Playback showed the advertised keys, raw call, manifest, cursor tail, refusal and `PASS`; the README's commands match the script. The cast had no recorded input or matches for the credential, host, user and local-path scans. The preserved `06-dialect-20261212.cast` matches the original, has mode 0600, and is outside the repository. No raw trace was preserved.

## 10. Integration

- [ ] 10.1 Add one link to `demos/qmacp/README.md` in `demos/README.md` and one in `crates/qmacp/README.md`, and fill the capability table in `demos/qmacp/README.md` (which demo shows which qmacp capability).
  - Verify: both links resolve; every capability named in the "What qmacp does on which agent" list of design.md that works on any agent appears in at least one row, or is listed as not shown.
- [ ] 10.2 Run `demos/qmacp/selftest.sh`, then `demos/qmacp/record.sh --all`.
  - Verify: the selftest exits 0; six casts exist under `target/qmacp-demos/`; each demo's `exit` file holds 0; `git status --porcelain` shows only the group 0 edits, files under `demos/qmacp/`, the two README edits and this change; the user's qmacp config directory and QueryMT session database have unchanged modification times.
- [ ] 10.3 Check `cargo tree -i qmacp --workspace --depth 1` for downstream packages and record any affected checks. Run `openspec validate add-qmacp-demos --strict`.
  - Verify: it reports the change as valid.

## Workflow follow-up

- Review each cast for paths, account names and tokens before sharing it.
- Open a separate change for each qmacp defect the user accepts from the list of task 3.3.
- Archive the change after review.
