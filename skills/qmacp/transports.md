# Pipe and proxy

`pipe` and `proxy` move raw JSON-RPC frames. They are for testing an agent with
hand-written frames, and for putting a stdio agent behind a WebSocket (or the
reverse). Global flags come before the subcommand. Neither runs inside `exec`.

```sh
qmacp --spawn 'my-agent --acp' pipe --init --rpc
qmacp --agent ws://127.0.0.1:3030/acp/ws pipe --linger 5
qmacp --quiet --permission reject-once --spawn 'my-agent --acp' pipe --auto-reply
qmacp --agent ws://127.0.0.1:3030/acp/ws proxy
qmacp --spawn 'my-agent --acp' proxy --listen ws://127.0.0.1:9000/acp
qmacp --spawn 'my-agent --acp' proxy --listen ws://0.0.0.0:9000/acp --listen-public
```

## pipe

- Each stdin line that is one JSON object is sent to the agent as written. qmacp
  sends no `initialize` itself. Blank lines are ignored; any other line gets a
  stderr diagnostic and is skipped, and later lines are still processed.
- Each inbound frame is printed as one stdout line with the same value and key
  order. Inbound text that is not JSON goes to stderr, never stdout.
- Inbound requests are printed and not answered. With `--auto-reply` they are
  answered by the permission policy (`--permission`) and the responders
  (`--reply*`, manifest replies). Nothing but frames reaches stdout.
- `--rpc`: a line `METHOD [PARAMS]` becomes a request with the next integer id
  (from 1), METHOD verbatim and PARAMS as inline JSON (default `{}`). A line
  that starts with `{` is sent as is, `#` lines are ignored, and a bad PARAMS
  gets a diagnostic and sends nothing.
- `--init`: sends `initialize` with the handshake flags (`--protocol-version`,
  `--client-capabilities`, `--advertise`, `--client-name`, `--meta` …), then
  `authenticate` with `--authenticate`, each after the previous one's response,
  before reading stdin. Their responses are printed. `--rpc` ids continue after
  the handshake's. A failed handshake ends `pipe` with that failure's exit code.
- Ends: after stdin ends, `pipe` waits until every request it sent is answered,
  up to `--linger SECS` (default 30; 0 does not wait), then exits 0. Requests
  still unanswered then exit 4. If the agent closes first: exit 0 when the close
  is clean and nothing is outstanding, else 2.
- Errors are one JSON line on stderr; stdout stays clean.

## proxy

- Forwards frames verbatim both ways between a client side and the agent. It
  sends nothing and answers nothing itself.
- `--listen -` (default): qmacp's own stdin and stdout are the client side. It
  exits 0 when stdin ends (after stopping the agent) and exits 2 within a second
  of the agent connection ending, even while stdin stays open, with the error on
  stderr.
- `--listen ws://HOST:PORT[/PATH]`: accepts WebSocket clients. Each client gets
  its own agent connection, so a `stdio:` agent starts one process per client.
  When either side of a pair ends, only that pair is closed and `proxy` keeps
  listening. `listening ws://HOST:PORT/PATH` is written to stderr (the bound
  port when PORT is 0) unless `--quiet`.
- Unlike `pipe`, `proxy` does not wait for outstanding responses.

## How they differ

| | `pipe` | `proxy` |
|---|---|---|
| Client side | stdin and stdout lines | stdin/stdout, or WebSocket clients |
| Sends frames itself | `--init`, `--rpc` ids | never |
| Answers agent requests | with `--auto-reply` | never |
| Waits for outstanding responses | yes (`--linger`) | no |

## `--listen-public`

A listen address that is not loopback exposes the agent to the network with no
authentication. `proxy` (and `serve`) exit 1 unless `--listen-public` is given.
Use it only on a network you trust.
