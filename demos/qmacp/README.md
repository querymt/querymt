# qmacp terminal demos

Run from the QueryMT repository root on Linux or macOS. You need Bash, git,
`jq`, GNU `timeout`, Node 22 or newer and npm, `opencode`, `claude`, `codex`,
and asciinema 3.x. Cargo builds `qmacp` and the `qmtcode` example. The two
pinned ACP adapters install locally under `target/qmacp-demos/tools`.

Install Rust with [rustup](https://rustup.rs/), Node from [nodejs.org](https://nodejs.org/)
or your OS package manager, and follow the [asciinema](https://docs.asciinema.org/manual/cli/installation/)
and [OpenCode](https://opencode.ai/docs/#install) install guides. The Claude
and Codex CLIs are available from npm as `@anthropic-ai/claude-code` and
`@openai/codex`. On macOS, add Homebrew coreutils' `gnubin` directory to
`PATH` for GNU `timeout`. `setup.sh` reports missing tools with install hints.

```sh
demos/qmacp/setup.sh
demos/qmacp/selftest.sh
QMACP_DEMO_AGENTS=mock demos/qmacp/probe.sh
```

The self-test and mock probe use no provider. For the live probe, choose the
agents to check and invoke `demos/qmacp/probe.sh --write` to update `compat.md`.
Live runs may consume paid quota. QueryMT uses the included `querymt.toml`
profile (`codex/gpt-5.6-luna`) and downloads its provider from the standard
registry. It needs a ChatGPT-backed Codex login in QueryMT's system keyring:
sign in with `qmt auth login codex` before running the live demos. This is
separate from the Codex CLI's own login. Setup builds `qmtcode` with OAuth
and keyring support. Override the profile with `QMT_DEMO_CONFIG` if needed;
the probe and firewall expect `always_ask` for edit tools and `shell`.

Run an implemented demo with its `run.sh`. Pass its directory name to
`demos/qmacp/record.sh` for an asciicast, or pass `--all` to record the numbered
run scripts. Recording runs the demo again. Select only agents that passed
check 2 in `compat.md`. A successful lab is removed; on failure its path is
saved to `lab-path` in the run output and the lab is kept for diagnosis.

## Capabilities by demo

| Demo | Portable qmacp commands and flags | Agent-specific behavior |
| --- | --- | --- |
| [01 Bake-off](01-bakeoff/README.md) | `prompt --new`, `--permission`, `--trace` | QueryMT can wait for idle; the adapters report when the prompt RPC returned. |
| [02 Relay](02-relay/README.md) | `new`, `prompt`, `--permission` | QueryMT `follow` and `prompt --delivery auto` observe and deliver callbacks and the redirect. |
| [03 Permission firewall](03-firewall/README.md) | `prompt`, `--permission`, `--reply-exec`, `--reply-timeout`, `--trace` | The policy only sees tools that the agent asks to run. |
| [04 Wireshark and tape](04-wireshark/README.md) | `caps --raw`, `pipe --init --rpc`, `proxy`, `serve`, `--trace` | The converted tape replays locally without the Claude adapter or a model. |
| [05 Multiverse](05-multiverse/README.md) | `prompt --cwd`, `inspect`, `fork`, `--permission`, `--trace` | Cursor forks need advertised boundaries; parallel branches need proven worktree isolation. |
| [06 Foreign dialect](06-dialect/README.md) | `caps --raw`, `call`, `ext`, `exec`, `--ext`, `--trace` | The manifest gates `_session/read` on an advertised adapter capability. |

Not shown in the six recordings: `sessions`, `status`, `set-mode`, `cancel`,
`close`, `listen`, `notify`, `--advertise`, and the `--reply*` variants other
than `--reply-exec` and `--reply-timeout`. Portable commands still depend on
what each agent advertises or implements; see the [probe results](compat.md).

## Configuration

| Variable | Default | Meaning |
| --- | --- | --- |
| `QMACP_DEMO_OUT` | `target/qmacp-demos` | Generated config, tools, per-run logs and casts; use a dedicated directory. |
| `QMACP_DEMO_LAB` | Fresh `/tmp/qmacp-demo.*` | Pin a new lab directory outside the repository. |
| `QMACP_BIN` | `target/debug/qmacp` | Use a prebuilt qmacp instead of building it. |
| `QMTCODE_BIN` | `target/debug/examples/qmtcode` | Use a prebuilt qmtcode instead of building it. |
| `CLAUDE_ACP_VERSION` | `0.114.0` | Claude ACP npm pin. |
| `CODEX_ACP_VERSION` | `2.13.0` | Codex ACP npm pin. |
| `QMACP_DEMO_AGENTS` | `qmt claude codex opencode` | Space-separated agent aliases to consider. |
| `QMACP_DEMO_AGENT` | `claude` for Multiverse | Select the agent for the Multiverse demo. |
| `QMT_DEMO_CONFIG` | `demos/qmacp/querymt.toml` | Private QueryMT instance's profile TOML. |
| `QMACP_DEMO_TIMEOUT` | `900` | Seconds allowed per prompt. |
| `QMACP_DEMO_PACE` | `0` (`1.5` for recording) | Seconds to pause between acts. |
| `NO_COLOR` | Unset | Disable color even on a terminal. |
| `PATH` | Inherited | The scripts put the chosen `qmacp` first. |
| `HOME` | Inherited | Kept for provider credentials. |
| `QMACP_CONFIG_DIR` | `$OUT/config` | Generated config directory, set by the scripts. |
| `QMACP_AGENT`, `QMACP_EXT_PATH` | Unset by the scripts | User overrides do not affect a demo. |
| `QMT_CONFIG_DIR`, `QMT_HOME` | `$LAB/qmt/config` | Config and provider registry for the private QueryMT process. |
| `QMT_SESSIONS_DB` | `$LAB/qmt/sessions.db` | Private session database, also passed as `--db`. |
| `QMT_NO_TELEMETRY` | `1` | Disables telemetry export for the private QueryMT process. |
| `RELAY_PLANNER` | `claude` | Agent for the relay planner. |
| `RELAY_IMPLEMENTER` | `codex` | Agent for the relay implementer. |
| `POLICY_ROOT` | The agent's worktree | Permission policy's root (set by the script). |
| `POLICY_AUDIT` | Per-run audit file | Permission decisions (set by the script). |
| `POLICY_AGENT` | Current agent alias | Label in permission audit rows (set by the script). |
| `QMACP_DEMO_INTERACTIVE` | Unset | Set to `1` for the optional interactive approval act. |
| `QMACP_DEMO_NTFY_TOPIC` | Unset | Topic for the optional phone approval act. |
| `QMACP_DEMO_NTFY_SERVER` | `https://ntfy.sh` | Server for phone approvals. |
| `MULTIVERSE_MODE` | `auto` | Set to `sequential` to force the fork fallback. |

## Safety

- Agents start outside the repository in disposable worktrees. `allow-once`
  approves tool requests by default. `reject-once` can refuse approvals but
  **neither is a sandbox**: agents that don't ask can still edit files.
- QueryMT uses real HOME for its provider login, a private database and a
  loopback port in 39300-39399. Only the server launched by the script is stopped.
  The scripts supply a generated qmacp config instead of using yours.
- Review casts, traces and agent text for paths, account names and secrets
  before sharing. Casts stay under `target/` and are not uploaded.
