# Tasks

This change sets `skip_specs: true` (demo scripts and documentation, no product behavior change), so no task covers spec scenarios. No Rust code changes, so there is no `cargo nextest` step; the checks are `demos/qmacp/selftest.sh`, the two script tests and the live demo runs. Live runs call paid providers with the user's logins; the user approved that for this change, and none of them runs in CI. Commands run from the repository root. Findings are recorded under their task with the date, the machine and the exact command.

Rule for every task from group 3 on: a step that fails because qmacp is wrong is not fixed here. Record the command, the trace file and the error under the task, tell the user, and take the fallback the design names or leave the task open with the blocker named.

## 1. Prerequisites and tool shapes

- [ ] 1.1 Add `demos/qmacp/setup.sh` (design D2): check Bash, git, jq, Node 22 or newer, npm, `opencode`, `claude` and `codex`, and print each missing tool with the command to get it; build `qmacp` (`cargo build -p qmacp`) and the `qmtcode` example (`cargo build -p querymt-agent --example qmtcode`); install `@agentclientprotocol/claude-agent-acp@0.114.0` and `@agentclientprotocol/codex-acp@2.13.0` with `npm install --prefix target/qmacp-demos/tools`; honor `QMACP_DEMO_OUT`, `QMACP_BIN`, `QMTCODE_BIN`, `CLAUDE_ACP_VERSION` and `CODEX_ACP_VERSION`.
  - Verify: after `demos/qmacp/setup.sh`, `target/debug/qmacp --version`, `target/debug/examples/qmtcode --help` and both files under `target/qmacp-demos/tools/node_modules/.bin/` run; a second run changes nothing and exits 0; with `node` removed from `PATH` it exits 1 and names Node.
- [ ] 1.2 Install asciinema 3.x (`brew install asciinema`) and record from `asciinema rec --help`: the spellings for the command to run, the idle-time limit, the window size, the title and overwriting an existing file; whether `rec` exits with the command's status; the default output format.
  - Verify: the version and the five spellings are recorded below this task. Design D5 follows them.
- [ ] 1.3 Ask the user to log in to Claude, Codex and OpenCode, and to name the QueryMT profile config to use (`QMT_DEMO_CONFIG`) or confirm the default profile.
  - Verify: the user's answer is recorded below this task. The logins are proven by probe check 2 in task 3.2.

## 2. Shared scaffolding

- [ ] 2.1 Add `demos/qmacp/lib.sh` (design D1, D2, D3, D5): output and lab directories with the cleanup rule; `PATH` set to the chosen `qmacp`; the generated `config.toml` and `QMACP_CONFIG_DIR`, with `QMACP_AGENT` and `QMACP_EXT_PATH` unset; agent selection from `QMACP_DEMO_AGENTS` with the skip line and the minimum check; `qmt_start` (free port in 39300-39399, own database, 30 s readiness wait, log file, stop on exit); the helpers `say`, `run`, `pace`, `events`, `prefix`, `need`; the exit trap; the `PASS`/`FAIL` line and the `exit` file.
  - Verify: covered by `selftest.sh` in 2.3. In addition, `qmt_start` then `qmacp --agent @qmt caps` prints an object with a non-null `querymt`, `lsof -i :3030` is unchanged before and after, and after the script exits no `qmtcode` process started by it remains (`pgrep -f "$LAB/qmt/sessions.db"` prints nothing).
- [ ] 2.2 Add `demos/qmacp/fixture.sh DIR` (design D4).
  - Verify: in a fresh directory, `npm test` exits non-zero with exactly one failing test; `git log --oneline` shows one commit and `git status --porcelain` is empty; running `fixture.sh` twice into two directories gives the same commit hash.
- [ ] 2.3 Add `demos/qmacp/selftest.sh` (design D13) with a `qmacp serve` script for the `@mock` agent: `bash -n` on every script under `demos/qmacp/`, `shellcheck` when installed, the fixture check of 2.2 plus a known patch that makes the test pass, `qmacp --agent @mock caps`, and one `prompt --new` against the mock shown through `events`. Later groups add their script tests to it.
  - Verify: `demos/qmacp/selftest.sh` exits 0 and makes no network connection (run it once with the network off, or with `HTTPS_PROXY=http://127.0.0.1:1`); breaking the `events` filter on purpose makes it exit non-zero.
- [ ] 2.4 Add `demos/qmacp/record.sh <demo>|--all` (design D5) using the spellings recorded in 1.2.
  - Verify: `demos/qmacp/record.sh` with a stand-in demo folder whose `run.sh` prints three lines and exits 3 writes `target/qmacp-demos/<name>.cast`, `asciinema play` shows the three lines, and `record.sh` exits 3. Remove the stand-in.
- [ ] 2.5 Add `demos/qmacp/README.md`: prerequisites, `setup.sh`, running and recording, the environment variable table (name, default, meaning) for every variable in design D1 to D5 and D8 to D12, and the safety notes (lab outside the repository, private QueryMT instance, `allow-once`, no sandbox, review a cast before sharing).
  - Verify: every command in the README runs as written; every `QMACP_DEMO_*`, `QMT_DEMO_*`, `RELAY_*`, `POLICY_*` and `*_ACP_VERSION` name found by `rg` in `demos/qmacp/` is in the table.

## 3. Compatibility probe

- [ ] 3.1 Add `demos/qmacp/probe.sh [--write]` with the eleven checks of design D6, each run with `--trace`, each output saved under `target/qmacp-demos/probe/<agent>/`, a `compat.json` summary, and `--write` regenerating `demos/qmacp/compat.md`.
  - Verify: `QMACP_DEMO_AGENTS=mock demos/qmacp/probe.sh` against the selftest mock completes, marks the checks the mock cannot do as `fail unsupported` or `n/a`, and exits 0; with an agent address that does not start it exits non-zero and names the agent.
- [ ] 3.2 Run `demos/qmacp/probe.sh --write` against `qmt`, `claude`, `codex` and `opencode`.
  - Verify: `demos/qmacp/compat.md` has a column per agent with the adapter versions and the date, and check 2 is `pass` for all four. An agent that cannot pass check 2 is reported to the user and left out of `QMACP_DEMO_AGENTS` until it does.
- [ ] 3.3 Record below this task, from the probe output: per agent the mode ids and config option ids (check 7); which tool kinds each agent asks permission for and in which mode (check 8); the JSON pointer of `sessionRead` in the `initialize` result (checks 1 and 9); whether fork into another worktree works (check 6); whether a `--reply-exec` program inherits the environment (check 11). List every finding that looks like a qmacp defect with its command, trace file and error, and report the list to the user.
  - Verify: the five facts are recorded for each agent, and the user has the defect list (or the note "none found").

## 4. Demo 1: bake-off

- [ ] 4.1 Add `demos/qmacp/01-bakeoff/` (`run.sh`, `task.md`, `review.md`) per design D7: parallel round, scoreboard table and `scoreboard.json`, review round under `--permission reject-once`.
  - Verify: `QMACP_DEMO_AGENTS=mock demos/qmacp/01-bakeoff/run.sh` exits 1 before any prompt and says it needs two agents; `selftest.sh` still passes.
- [ ] 4.2 Run `demos/qmacp/01-bakeoff/run.sh` with all agents that passed 3.2.
  - Verify: last line `PASS`; `target/qmacp-demos/01-bakeoff/scoreboard.json` has one row per agent with `stopReason`, tokens (a number or `n/a`), seconds, lines changed, test result, verdict line and clean-worktree flag; the user's checkout is unchanged (`git status --porcelain` equal before and after).
- [ ] 4.3 Add `demos/qmacp/01-bakeoff/README.md` (story, the commands shown, pass condition, per-agent differences from `compat.md`) and record the cast with `demos/qmacp/record.sh 01-bakeoff`.
  - Verify: `asciinema play target/qmacp-demos/01-bakeoff.cast` shows both rounds and the scoreboard; the README's commands match `run.sh`.

## 5. Demo 2: relay

- [ ] 5.1 Add `demos/qmacp/02-relay/relay.sh` (`dispatch ROLE BRIEF_FILE`, `finish`) per design D8: callback registration file, detached worker, result file, callback payload in the `skills/qmacp/callbacks.md` frontmatter format, `delivered`/`failed` state.
  - Verify: with `RELAY_PLANNER=mock` and a `qmacp serve` conductor on a WebSocket (`serve --listen ws://127.0.0.1:0`), `relay.sh dispatch planner brief.md` returns within 2 s with a `callbackId`, the callback file goes `registered` then `delivered`, and the mock conductor's trace holds one `session/prompt` whose text starts with `---\ntype: qmacp_callback`. Add this check to `selftest.sh`.
- [ ] 5.2 Add `demos/qmacp/02-relay/run.sh` and `conductor.md` per design D8: conductor session on the private QueryMT instance, the linked `skills/qmacp`, the `follow` loop, the redirect after the planner's callback, the 20-minute bound.
  - Verify: `demos/qmacp/02-relay/run.sh` ends with `PASS`; `$LAB/relay/callbacks/` holds two `delivered` files; the output names the delivery kind of the redirect; the implementer's worktree has a diff. Run it three times and record how many pass; if fewer than two, tighten `conductor.md` and repeat.
- [ ] 5.3 Add `demos/qmacp/02-relay/README.md` (with the sequence diagram of design D8 as mermaid, and the split between commands that work on any agent and QueryMT-only live control) and record the cast.
  - Verify: the cast shows both dispatches, both callbacks and the redirect receipt; the README's commands match the scripts.

## 6. Demo 3: permission firewall

- [ ] 6.1 Add `demos/qmacp/03-firewall/policy.sh` and `policy.test.sh` per design D9. The test requests are copied from the permission requests in the probe traces of 3.2 (one per rule, one with no `allow_once` or `reject_once` option, one malformed).
  - Verify: `bash demos/qmacp/03-firewall/policy.test.sh` exits 0; changing the deny list so `rm` is allowed makes it fail. Add it to `selftest.sh`.
- [ ] 6.2 Add `demos/qmacp/03-firewall/run.sh` and `task.md` per design D9: one run per agent in the mode recorded in 3.3, `--reply-exec` for `session/request_permission`, the audit table, the optional `--permission ask` act, and `approve-ntfy.sh` for the optional ntfy act.
  - Verify: `demos/qmacp/03-firewall/run.sh` ends with `PASS`; the audit log has at least one `allow` and one `reject` line for every agent that asks; `build/` exists in each of their worktrees; an agent that never asks is named as skipped. With `QMACP_DEMO_NTFY_TOPIC` set and no reply sent, the ntfy act's request is answered with an error after its timeout and the tool does not run.
- [ ] 6.3 Add `demos/qmacp/03-firewall/README.md` (the rules in order, the fail-closed cases, the `--reply-exec` security note from `crates/qmacp/README.md`, what leaves the machine in the ntfy act) and record the cast.
  - Verify: the cast shows an allowed edit, a rejected `rm` and the audit table; the README's rule list matches `policy.sh`.

## 7. Demo 4: wireshark and tape

- [ ] 7.1 Add `demos/qmacp/04-wireshark/tape2script.mjs` and `tape2script.test.mjs` per design D10, step 4.
  - Verify: `node --test demos/qmacp/04-wireshark/tape2script.test.mjs` passes and covers: request and response pairing, `[initialize]`, `match` on `/sessionId` and `/prompt/0/text` and never on `cwd`, verbatim `raw` notifications, an agent-to-client request, dropped nulls with the count on stderr, the duplicate-rule warning, an unanswered request as `no_reply`, and `qmacp serve` accepting the output. Add it to `selftest.sh`.
- [ ] 7.2 Add `demos/qmacp/04-wireshark/run.sh` per design D10: capability matrix, `pipe --init --rpc`, the traced proxy with its port read from stderr, the tape summary, conversion, replay and the text comparison.
  - Verify: `demos/qmacp/04-wireshark/run.sh` ends with `PASS`; the tape holds `conn: "client"` and `conn: "agent"` records in both directions; the replay step runs with the network off and prints the same answer text as the live step; no `claude-agent-acp` or proxy process remains afterwards.
- [ ] 7.3 Add `demos/qmacp/04-wireshark/README.md` (including the editor variant: the agent command `qmacp --trace FILE --agent @claude proxy`, and the limits of a converted tape) and record the cast.
  - Verify: the cast shows the matrix, raw frames, the tape summary and the replay; the README's commands match `run.sh`.

## 8. Demo 5: multiverse

- [ ] 8.1 Add `demos/qmacp/05-multiverse/` (`run.sh`, `reproduce.md`, `approaches/`) per design D11, with the run-time fallback to sequential branches and the whole-session fork when no cursor is forkable.
  - Verify: `demos/qmacp/05-multiverse/run.sh` with the default agent ends with `PASS`: three distinct new session ids, each branch reached `done`, the table has test result, lines changed and tokens per branch, and the output says whether it ran in parallel or in sequence. Forcing the fallback (`MULTIVERSE_MODE=sequential`) also ends with `PASS` and leaves three patch files.
- [ ] 8.2 Run it once with each other agent whose probe check 6 passed and record the result under this task.
  - Verify: each run's last line and mode are recorded; an agent that fails is listed in the README as unsupported with the error.
- [ ] 8.3 Add `demos/qmacp/05-multiverse/README.md` and record the cast.
  - Verify: the cast shows the cursor list, the three forks and the result table; the README's commands match `run.sh`.

## 9. Demo 6: foreign dialect

- [ ] 9.1 Add `demos/qmacp/06-dialect/adapters.toml` per design D12, with the `requires.initialize` pointer recorded in 3.3.
  - Verify: `qmacp --ext demos/qmacp/06-dialect/adapters.toml ext list --offline` lists `session read` and `session poll` under `adapters` with nothing under `skipped`; `ext describe adapters session poll` shows both positional arguments. Add the offline listing to `selftest.sh`.
- [ ] 9.2 Add `demos/qmacp/06-dialect/run.sh` and `task.md` per design D12 (the six acts, the reader loop, the restart on `invalid_cursor`, the gate act with `--trace`).
  - Verify: `demos/qmacp/06-dialect/run.sh` ends with `PASS`: `session read` returned a `cursorId` and at least one replayed event on one adapter, a later `session poll` succeeded, and the gate act exited 3 with `kind: "unsupported"` while its trace holds no request other than `initialize`. The output states whether events arrived before the writer finished.
- [ ] 9.3 Add `demos/qmacp/06-dialect/README.md` (the manifest explained key by key, with a link to `skills/qmacp/extensions.md`) and record the cast.
  - Verify: the cast shows the advertised keys, the raw call, the manifest, the tail and the refusal; the README's commands match `run.sh`.

## 10. Integration

- [ ] 10.1 Add one link to `demos/qmacp/README.md` in `demos/README.md` and one in `crates/qmacp/README.md`, and fill the capability table in `demos/qmacp/README.md` (which demo shows which qmacp capability).
  - Verify: both links resolve; every capability named in the "What qmacp does on which agent" list of design.md that works on any agent appears in at least one row, or is listed as not shown.
- [ ] 10.2 Run `demos/qmacp/selftest.sh`, then `demos/qmacp/record.sh --all`.
  - Verify: the selftest exits 0; six casts exist under `target/qmacp-demos/`; each demo's `exit` file holds 0; `git status --porcelain` shows only files under `demos/qmacp/`, the two README edits and this change; the user's qmacp config directory and QueryMT session database have unchanged modification times.
- [ ] 10.3 Run `openspec validate add-qmacp-demos --strict`.
  - Verify: it reports the change as valid.

## Workflow follow-up

- Review each cast for paths, account names and tokens before sharing it.
- Open a separate change for each qmacp defect the user accepts from the list of task 3.3.
- Archive the change after review.
