# qmacp-transports Specification

## Purpose

Lets qmacp reach any ACP agent through one address syntax, over stdio or WebSocket, pass raw JSON-RPC between stdin/stdout and an agent, bridge a client to an agent, and act as a scripted mock agent for testing ACP clients.

## Requirements

### Requirement: Agents are named by one address syntax

The global `-a/--agent ADDR` SHALL accept a `ws://` or `wss://` URL, `stdio:PROGRAM ARGS`, the shorthand `HOST[:PORT][/PATH]`, or `@NAME` for a config file entry. `--url ADDR` SHALL accept the WebSocket forms, and `--spawn 'PROGRAM ARGS'` SHALL equal `--agent 'stdio:PROGRAM ARGS'`. Giving more than one of the three flags, another URL scheme, or an unknown `@NAME` SHALL exit 1 before anything is started or connected.

#### Scenario: Agent flag with a stdio address
- **WHEN** a user runs `qmacp --agent 'stdio:mock-agent --stdio' caps`
- **THEN** qmacp starts `mock-agent` with the argument `--stdio` and talks to it over its stdin and stdout

#### Scenario: Spawn and url together are rejected
- **WHEN** a user passes both `--spawn` and `--url`
- **THEN** qmacp exits 1 without starting a process or connecting

#### Scenario: Unknown scheme is rejected
- **WHEN** a user runs `qmacp --agent http://127.0.0.1:3030/ caps`
- **THEN** qmacp exits 1 without connecting

#### Scenario: Unknown agent name is rejected
- **WHEN** a user runs `qmacp --agent @nope caps` and the config file has no `[agent.nope]`
- **THEN** qmacp exits 1 naming `nope`

### Requirement: The address has a fixed resolution order

With no address flag, qmacp SHALL use the `QMACP_AGENT` environment variable, which takes any address form. Without it, qmacp SHALL use the config file's `default_agent`. Without that, it SHALL use the shorthand `127.0.0.1`.

#### Scenario: Environment address is used when no flag is given
- **WHEN** `QMACP_AGENT` is `stdio:mock-agent --stdio` and a user runs `qmacp caps`
- **THEN** qmacp starts `mock-agent`

#### Scenario: Flag overrides the environment address
- **WHEN** `QMACP_AGENT` is `ws://127.0.0.1:1/` and a user runs `qmacp --agent 'stdio:mock-agent --stdio' caps`
- **THEN** qmacp starts `mock-agent` and opens no WebSocket

#### Scenario: Default address is the local QueryMT server
- **WHEN** no flag, variable or config file names an address
- **THEN** qmacp connects to `ws://127.0.0.1:3030/acp/ws`

### Requirement: WebSocket URLs are used as given

A `ws://` or `wss://` URL SHALL be used exactly as given: qmacp SHALL NOT add a port or a path to it. Only the `HOST[:PORT][/PATH]` shorthand SHALL get the defaults `ws://`, port 3030 and path `/acp/ws`. A `ws://` URL to a non-loopback host SHALL still require `--allow-insecure`. qmcp's `--url` and `QMCP_ACP_URL` SHALL follow the same rules.

#### Scenario: Full URL keeps its root path
- **WHEN** a user runs `qmacp --agent ws://127.0.0.1:9000/ caps`
- **THEN** the WebSocket handshake goes to port 9000 with request path `/`

#### Scenario: Full URL without a port uses the scheme default
- **WHEN** the address is `wss://agent.example/acp`
- **THEN** qmacp connects to port 443, not 3030

#### Scenario: Shorthand keeps the QueryMT defaults
- **WHEN** a user runs `qmacp --agent 127.0.0.1 caps`
- **THEN** qmacp connects to `ws://127.0.0.1:3030/acp/ws`

#### Scenario: qmcp uses a full URL as given
- **WHEN** qmcp is started with `--url ws://127.0.0.1:9000/`
- **THEN** its ACP connections go to request path `/`, not `/acp/ws`

### Requirement: Agents can be spawned over stdio

A `stdio:` address SHALL start PROGRAM with its arguments split by the `exec` quoting rules, without a shell, and exchange newline-delimited JSON-RPC over the child's stdin and stdout. Every command that does not need a QueryMT extension SHALL work over it. Connection logs and errors SHALL name the program only, never its arguments. `-H`, `--cacert` or `--allow-insecure` with a stdio address SHALL exit 1.

#### Scenario: Caps over a spawned stdio agent
- **WHEN** a user runs `qmacp --spawn 'mock-agent --stdio' caps` and the child answers `initialize` on stdout
- **THEN** `caps` prints the agent info from that response and exits 0

#### Scenario: Spawn arguments stay out of logs
- **WHEN** a user runs `qmacp --spawn 'mock-agent --token s3cret' caps` and the command fails
- **THEN** stdout and stderr name `mock-agent` and do not contain `s3cret`

#### Scenario: Header with a stdio address is rejected
- **WHEN** a user runs `qmacp --spawn 'mock-agent' -H 'X-A: b' caps`
- **THEN** qmacp exits 1 without starting the program

### Requirement: Spawned agent output is handled predictably

qmacp SHALL forward the agent's stderr to its own stderr unless `--agent-stderr null` is given; `--quiet` SHALL NOT silence it. A stdout line that is not JSON SHALL become a stderr diagnostic and be skipped. If the agent exits before the command finishes, the command SHALL fail with exit 2 and `kind: "agent_exited"`, and the error SHALL carry `agentExit` with `status` or `signal` and `stderrTail`, the last 4096 bytes of the agent's stderr.

#### Scenario: Non-JSON stdout line is skipped
- **WHEN** the child prints `starting...` before its `initialize` response
- **THEN** the command still succeeds and the line appears only as a stderr diagnostic

#### Scenario: Child exits before answering
- **WHEN** the spawned program writes `boom` to stderr and exits with status 1 before answering `initialize`
- **THEN** qmacp exits 2 with `kind: "agent_exited"`, `agentExit.status` equal to 1 and `agentExit.stderrTail` containing `boom`

#### Scenario: Quiet keeps agent stderr
- **WHEN** a user runs `qmacp --quiet --spawn 'mock-agent' caps` and the agent writes `warn` to stderr
- **THEN** qmacp's stderr holds `warn` and no connection log line

### Requirement: Spawned agents are stopped with their descendants

When qmacp finishes, it SHALL close the agent's stdin and wait up to 5 seconds. If the agent is still running, qmacp SHALL terminate the agent and every process the agent started, and force-kill any that remain 2 seconds later, before qmacp itself exits. When qmacp receives an interrupt or termination signal, it SHALL stop the agent the same way without the 5-second wait, then end by that signal.

#### Scenario: Child is terminated after the command
- **WHEN** a command finishes against a child that ignores stdin EOF
- **THEN** qmacp exits within 8 seconds and the child is no longer running

#### Scenario: Grandchild is terminated with the agent
- **WHEN** the spawned program is a wrapper that starts the real agent as its own child and ignores stdin EOF
- **THEN** neither the wrapper nor the real agent is running after qmacp exits

#### Scenario: Interrupt stops the agent
- **WHEN** `qmacp --spawn 'mock-agent' caps` is waiting for the `initialize` response and receives SIGINT
- **THEN** the agent is no longer running after qmacp ends, and qmacp's wait status reports SIGINT

### Requirement: A connection end is clean or failed

qmacp SHALL treat a connection end as clean when a WebSocket agent completes the close handshake, or when a spawned agent closes its stdout and exits with status 0. Any other end SHALL be a failure. `listen` and `pipe` use this distinction as their own requirements say. Every other command SHALL fail with exit 2 when the connection ends while it waits for a response.

#### Scenario: Dropped WebSocket without close is a failure
- **WHEN** `qmacp listen` is running and the server drops the TCP connection without a close frame
- **THEN** qmacp exits 2

#### Scenario: Clean close during a call is still a failure
- **WHEN** the agent closes the connection cleanly while `qmacp call _x/m` waits for its response
- **THEN** qmacp exits 2

### Requirement: WebSocket connections have a connect timeout

`--connect-timeout SECONDS` (integer 1–300, default 10) SHALL bound opening a WebSocket connection, including the TLS and WebSocket handshakes. On expiry qmacp SHALL exit 2 with `kind: "connection"`. Zero, a value out of range or a non-integer SHALL be a usage error.

#### Scenario: Connect timeout is honoured
- **WHEN** a server accepts the TCP connection but never answers the WebSocket handshake, and a user runs `qmacp --connect-timeout 1 caps`
- **THEN** qmacp exits 2 after about one second

### Requirement: WebSocket connections accept custom headers and trust roots

Repeated `-H/--header 'Name: value'` SHALL add handshake headers to outbound WebSocket connections. Header values SHALL never appear in stderr logs, traces or error output. `--cacert PATH` SHALL add PEM roots to the system trust roots, and SHALL be enough on its own when the system has none. An invalid header or unreadable PEM file SHALL exit 1 before connecting.

#### Scenario: Custom header is sent in the handshake
- **WHEN** a user runs `qmacp -H 'Authorization: Bearer s3cret' caps`
- **THEN** the server's handshake request carries that header

#### Scenario: Header values are redacted from failures
- **WHEN** the same command fails to connect
- **THEN** stdout and stderr do not contain `s3cret`

#### Scenario: Malformed header is rejected
- **WHEN** a user passes `-H 'NoColon'`
- **THEN** qmacp exits 1 without connecting

#### Scenario: Cacert works without system roots
- **WHEN** the system trust store is empty and a user gives `--cacert ca.pem` for a server whose certificate chains to `ca.pem`
- **THEN** the TLS connection is trusted

### Requirement: Pipe connects stdin and stdout to the agent verbatim

`qmacp pipe` SHALL send each stdin line that is one JSON object to the agent, without sending `initialize` itself, and print each inbound frame verbatim as one stdout line. Blank lines SHALL be ignored. Any other line SHALL produce a stderr diagnostic and not be sent. Inbound text that is not JSON SHALL go to stderr, never to stdout. Only with `--auto-reply` SHALL qmacp answer inbound requests, using its permission policy and responders.

#### Scenario: Pipe forwards frames both ways
- **WHEN** stdin carries an `initialize` request with id 1 and the server answers it
- **THEN** the server receives that request verbatim and stdout prints the response verbatim

#### Scenario: Pipe does not answer inbound requests by default
- **WHEN** the server sends a `session/request_permission` request during `pipe`
- **THEN** the request is printed to stdout and qmacp sends no reply of its own

#### Scenario: Invalid stdin line is skipped
- **WHEN** a stdin line is `not json`
- **THEN** nothing is sent for it, a diagnostic is written to stderr, and later lines are still processed

#### Scenario: Pretty-printed frame is printed on one line
- **WHEN** a WebSocket agent sends one frame whose text spans several lines
- **THEN** stdout holds it as one line with the same value and key order

### Requirement: Pipe line mode builds requests

With `pipe --rpc`, a stdin line `METHOD [PARAMS]` SHALL be sent as a request with METHOD verbatim, PARAMS as inline JSON (default `{}`) and an id that qmacp generates: integers counting up from 1. A line that starts with `{` SHALL be sent as is. Lines that start with `#` SHALL be ignored. Invalid PARAMS SHALL produce a stderr diagnostic and send nothing.

#### Scenario: Line mode assigns ids
- **WHEN** stdin holds the lines `initialize {"protocolVersion":1}` and `session/list`
- **THEN** the server receives `initialize` with id 1 and those params, then `session/list` with id 2 and params `{}`

#### Scenario: Line mode passes raw frames through
- **WHEN** a line is `{"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":"s1"}}`
- **THEN** the server receives that notification verbatim, with no id

#### Scenario: Line mode rejects bad params
- **WHEN** a line is `session/new {bad`
- **THEN** nothing is sent for it, a diagnostic is written to stderr, and later lines are still processed

### Requirement: Pipe can do the handshake first

With `pipe --init`, qmacp SHALL send `initialize` with its handshake options, and `authenticate` when `--authenticate` is set, before it reads stdin. It SHALL print their responses like any other inbound frame. Ids generated by `--rpc` SHALL continue after the handshake's ids. A failed handshake SHALL end `pipe` with that failure's exit code.

#### Scenario: Init then a line-mode session
- **WHEN** a user pipes the line `session/new {"cwd":"/w","mcpServers":[]}` into `qmacp --spawn 'mock-agent' pipe --init --rpc`
- **THEN** the agent receives `initialize` with id 1, then `session/new` with id 2, and stdout holds both responses in that order

### Requirement: Pipe finishes after outstanding requests

After stdin ends, `pipe` SHALL wait until every request it sent has a response, up to `--linger SECONDS` (default 30; 0 means do not wait), then exit 0. Requests still unanswered when the linger expires SHALL exit 4. If the agent ends the connection first, `pipe` SHALL exit 0 when the end is clean and no request is outstanding, and 2 otherwise.

#### Scenario: Pipe waits for the last response
- **WHEN** stdin ends right after a request that the server answers 1 second later
- **THEN** the response is printed and `pipe` exits 0

#### Scenario: Linger expiry with an unanswered request
- **WHEN** `pipe --linger 1` reaches EOF with a request the server never answers
- **THEN** `pipe` exits 4 after about one second

#### Scenario: Agent close with nothing outstanding is success
- **WHEN** the agent answers the only request and then closes the connection cleanly while stdin is still open
- **THEN** `pipe` exits 0 within one second

#### Scenario: Agent close with a pending request fails
- **WHEN** the agent closes the connection cleanly without answering a request `pipe` sent
- **THEN** `pipe` exits 2

### Requirement: Proxy forwards frames between a client and the agent

`qmacp proxy` SHALL forward frames verbatim both ways between a client side and the agent address, and SHALL NOT send or answer anything itself. `--listen -` (the default) SHALL use qmacp's own stdin and stdout as the client side. `--listen ws://HOST:PORT[/PATH]` SHALL accept WebSocket clients, each with its own agent connection. A non-loopback listen address SHALL require `--listen-public`, otherwise exit 1.

#### Scenario: Stdio-to-WebSocket proxy relays a call
- **WHEN** an editor sends `initialize` to `qmacp --agent ws://127.0.0.1:3030/acp/ws proxy`
- **THEN** the agent receives that frame verbatim and the editor receives the response verbatim

#### Scenario: Public listener requires an explicit flag
- **WHEN** a user runs `qmacp proxy --listen ws://0.0.0.0:9000/acp` without `--listen-public`
- **THEN** qmacp exits 1 and does not listen

#### Scenario: WebSocket clients get separate agents
- **WHEN** two clients connect to `qmacp --spawn 'mock-agent' proxy --listen ws://127.0.0.1:0/acp`
- **THEN** two `mock-agent` processes run, and each client's frames reach only its own agent

### Requirement: Proxy ends with either side

With a stdio client side, `proxy` SHALL exit 0 when stdin ends, after stopping the agent connection, and SHALL exit 2 within one second of the agent connection ending, even while stdin stays open. With a WebSocket listener, the end of either side SHALL close only that client's pair, and `proxy` SHALL keep listening. Unlike `pipe`, `proxy` SHALL NOT wait for outstanding responses.

#### Scenario: Proxy closes downstream when upstream closes
- **WHEN** the agent connection closes during `qmacp proxy` while its stdin stays open
- **THEN** qmacp closes stdout and exits 2 within one second, with the error on stderr

#### Scenario: Proxy exits when the client side ends
- **WHEN** the client closes qmacp's stdin during `qmacp --spawn 'mock-agent' proxy`
- **THEN** qmacp stops the agent and exits 0

#### Scenario: Listener survives one client leaving
- **WHEN** one of two WebSocket clients disconnects
- **THEN** its agent connection is closed, the other client keeps working, and a third client can still connect

### Requirement: Listeners report their address

With `--listen ws://HOST:PORT[/PATH]`, `proxy` and `serve` SHALL write one line `listening ws://HOST:PORT/PATH` to stderr once they accept connections, unless `--quiet`. When PORT is 0, the line SHALL show the port that was bound.

#### Scenario: Listener reports the chosen port
- **WHEN** a user runs `qmacp serve --script s.toml --listen ws://127.0.0.1:0/acp`
- **THEN** stderr holds a `listening ws://127.0.0.1:` line with a non-zero port, and a client can connect to that address

### Requirement: Serve runs a scripted mock agent

`qmacp serve --script FILE` SHALL act as an ACP agent on `--listen -` (its own stdin and stdout, the default) or `--listen ws://HOST:PORT[/PATH]`, under the `--listen-public` rule. The script is TOML with `version` (integer, required, must be `1`), `initialize` (table: the initialize result; default protocol version 1, no capabilities, agent name `qmacp-serve`) and `[[rule]]` tables. An unknown key, wrong type or invalid value SHALL exit 1 before listening.

#### Scenario: Serve answers a scripted method
- **WHEN** the script has a rule `method = "session/new"` with result `{sessionId = "s1"}` and a client sends `session/new`
- **THEN** the client receives result `{"sessionId":"s1"}` with the request's id

#### Scenario: Serve answers initialize by default
- **WHEN** the script has no `initialize` key and no rule for it, and a client sends `initialize`
- **THEN** the client receives a result with `protocolVersion: 1` and agent name `qmacp-serve`

#### Scenario: Invalid script is rejected before listening
- **WHEN** the script has a rule with both `result` and `error`
- **THEN** `serve` exits 1 and does not accept connections

### Requirement: Serve rules match deterministically

Each `[[rule]]` SHALL have `rule.method` (string, required: an exact name or a prefix ending in `*`) and MAY have `rule.match` (table of JSON pointer to value, compared with the message params; default empty). The first rule in file order whose method and every match value fit SHALL handle the message. A rule for `initialize` SHALL take precedence over the `initialize` key. A request no rule handles SHALL get `-32601`. A notification no rule handles SHALL be ignored.

#### Scenario: First matching rule wins
- **WHEN** two rules match `session/prompt` and only the second has `match = {"/sessionId" = "s2"}`, and a client prompts `s2`
- **THEN** the first rule answers

#### Scenario: Prefix rule matches a method family
- **WHEN** a rule has `method = "_querymt/*"` with an error outcome of code -32601 and a client sends `_querymt/profiles`
- **THEN** that rule answers

#### Scenario: Unscripted method gets method not found
- **WHEN** a client sends a method no rule matches
- **THEN** the client receives error -32601

### Requirement: Serve rules have exactly one outcome

A rule SHALL have exactly one of:

- `rule.result`: any value, sent as the result.
- `rule.error`: table with `code` (integer), `message` (string) and optional `data`.
- `rule.no_reply = true`: send no response.
- `rule.close = true`: end this connection without a response.
- `rule.exit`: integer 0–255; end the `serve` process with that status.

When the message is a notification, `result` and `error` SHALL send nothing.

#### Scenario: No-reply rule leaves the request unanswered
- **WHEN** a rule for `_x/slow` has `no_reply = true` and a client sends `_x/slow`, then `_x/other`
- **THEN** the client gets a response for `_x/other` only

#### Scenario: Close rule drops the connection
- **WHEN** a rule for `_x/bye` has `close = true` and a client sends `_x/bye` on `--listen -`
- **THEN** `serve` closes stdout without a response and exits 0

#### Scenario: Exit rule ends serve with a status
- **WHEN** a rule for `initialize` has `exit = 1` and a client sends `initialize`
- **THEN** the `serve` process exits with status 1 without a response

### Requirement: Serve rules can act before the outcome

Before its outcome, a rule SHALL apply in this order:

- `rule.delay_ms`: integer 0–600000, default 0; wait that long.
- `rule.raw`: array of strings, default empty; write each as one unparsed line or text frame.
- `rule.notifications`: array of frames, default empty; send each.
- `rule.requests`: array of `{method, params}`, default empty; send each as a request with id `serve-N` and wait up to 10 seconds for its answer.

#### Scenario: Serve sends rule notifications before the result
- **WHEN** a matching rule has one notification frame
- **THEN** the client receives that frame before the response

#### Scenario: Delay rule answers late
- **WHEN** a rule has `delay_ms = 500` and a result
- **THEN** the client receives the response no sooner than 500 ms after its request

#### Scenario: Raw rule writes a non-JSON line
- **WHEN** a rule for `initialize` has `raw = ["starting..."]` and a result
- **THEN** the client receives the line `starting...` and then the response

#### Scenario: Serve sends an agent-to-client request and waits
- **WHEN** a rule for `session/prompt` has one entry in `requests` with method `session/request_permission`, and the client answers it
- **THEN** the client receives that request with id `serve-1` before the `session/prompt` response, and the response is sent after the client's answer

### Requirement: Serve substitutes request values

In `result`, `error`, `notifications` and `requests`, a string exactly `"{params:POINTER}"` SHALL be replaced by the value at that JSON pointer in the request params, or `null` if absent, and a string exactly `"{id}"` by the request id. No other interpolation SHALL happen.

#### Scenario: Params placeholder is substituted
- **WHEN** a rule's notification contains `sessionId = "{params:/sessionId}"` and the request has `sessionId: "s9"`
- **THEN** the sent notification carries `sessionId: "s9"`
