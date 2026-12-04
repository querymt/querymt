# Connecting to an agent

qmacp works with any ACP agent. Choose the agent before the subcommand.

```sh
qmacp --quiet --agent ws://127.0.0.1:3030/acp/ws caps
qmacp --quiet --agent 10.0.0.5:3031 caps
qmacp --quiet --agent 'stdio:my-agent --acp' caps
qmacp --quiet --spawn 'my-agent --acp' prompt --new --cwd /work/repo 'hello'
qmacp --quiet --agent @staging caps
```

## Address forms

- `ws://HOST[:PORT][/PATH]` or `wss://…`: a full URL, used exactly as given. No
  port 3030 or `/acp/ws` is added; a missing port is the scheme default.
- `HOST[:PORT][/PATH]`: shorthand for a QueryMT server (`ws://`, port 3030,
  path `/acp/ws`).
- `stdio:PROGRAM ARGS`: start the agent as a child process (no shell; quoting as
  in `exec` lines) and talk newline-delimited JSON on its stdin and stdout.
- `@NAME`: the `[agent.NAME]` entry of the config file.

`--agent`/`-a`, `--url`/`-u` and `--spawn` give the address; at most one may be
used. Without one: `QMACP_AGENT`, then the config's `default_agent`, then
`127.0.0.1`.

## WebSocket options

`--connect-timeout SECS` (1-300), `-H 'Name: value'` (repeatable, values are
never printed), `--cacert PATH` (PEM roots), `--allow-insecure`. They are errors
with a `stdio:` address.

## Stdio agents

- Their stderr goes to qmacp's stderr (`--agent-stderr null` drops it). The last
  4 KiB is in `agentExit.stderrTail` when the agent exits before answering
  (`kind: "agent_exited"`, exit 2).
- qmacp closes the agent's stdin, waits 5 s, sends SIGTERM to its process group,
  waits 2 s, then SIGKILL. SIGINT, SIGTERM and SIGHUP to qmacp do the same.
- `--permission` defaults to `allow-once`: a local agent's tool calls are
  approved. Pass `--permission reject-once` or `cancel` when that is not wanted.

## Agents without QueryMT extensions

`caps` shows `querymt: null`. `prompt` works and ends with
`observationState: "prompt_returned"` (no idle wait). Existing sessions are
opened with `session/resume` only if the agent advertises it, and with
`session/load` only if `loadSession` is true; with neither, the command exits 3
with `kind: "unsupported"` and sends nothing. QueryMT-only commands (`follow`,
`watch`, `runtime`, `steer`, `queue`, …) exit 3 with `kind: "unsupported"`.

## Config file

`config.toml` in `QMACP_CONFIG_DIR` or the user config directory
(`…/qmacp/`); `--config PATH`, `--no-config`. It is a secrets file when it
holds headers: keep it owner-readable only.

```toml
version = 1
default_agent = "local"

[defaults]
permission = "reject-once"
request_timeout_secs = 60

[agent.local]
address = "127.0.0.1"

[agent.tool]
address = "stdio:my-agent --acp"
permission = "cancel"
```

Keys: `version` (must be 1), `default_agent`, `[defaults]` and `[agent.NAME]`
(`address` required; `headers`, `cacert`, `permission`, `request_timeout_secs`
1-86400, `connect_timeout_secs` 1-300, `meta`, `advertise`, `client_name`,
`client_version`, `authenticate`, `ext`). `permission = "ask"` prompts on the
terminal like `--permission ask` (see [Observe and respond](inbound.md)). Precedence: flag, `QMACP_AGENT`, agent entry,
`[defaults]`, built-in. See the README "Config file" table for types and limits.
