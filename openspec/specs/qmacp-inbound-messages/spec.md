# qmacp-inbound-messages Specification

## Purpose

Lets a user observe every message an ACP agent sends, filter and capture extension traffic, and answer agent-to-client requests with scripted replies, so custom extensions can be exercised in both directions at runtime.

## Requirements

### Requirement: Listen prints matching inbound messages

`qmacp listen` SHALL initialize the connection and print each matching inbound request and notification verbatim as one NDJSON line. It SHALL NOT print responses to qmacp's own requests. Repeated `--method M` SHALL match exact names or a prefix ending in `*`. Repeated `--match POINTER=JSON` SHALL require equal values at those JSON pointers. With no filters, every message matches. qmacp SHALL still answer inbound requests by its normal rules.

#### Scenario: Listen filters by method prefix
- **WHEN** a user runs `qmacp listen --method '_querymt/session/*' --count 1` and the agent sends `_querymt/mesh/nodesChanged`, then `_querymt/session/runtimeChanged`
- **THEN** stdout holds only the `_querymt/session/runtimeChanged` frame, verbatim

#### Scenario: Listen filters by JSON pointer
- **WHEN** a user runs `qmacp listen --match '/params/sessionId="s2"' --count 1` and `session/update` frames for `s1`, then `s2` arrive
- **THEN** stdout holds only the `s2` frame

#### Scenario: Listen prints an inbound request and still answers it
- **WHEN** `qmacp listen --count 1` runs and the agent sends the request `fs/read_text_file` with id 4
- **THEN** stdout holds that request frame and the agent receives error -32601 for id 4

### Requirement: Listen does not drop messages

`listen` SHALL print every matching message, in the order received, however slowly stdout is read. It SHALL NOT discard messages to keep up with the agent.

#### Scenario: Burst of notifications is printed completely
- **WHEN** the agent sends 5000 numbered notifications at once and a user runs `qmacp listen --count 5000`
- **THEN** stdout holds all 5000 in order and the exit status is 0

### Requirement: Listen is bounded by count, timeout and close

`--count N` SHALL make `listen` exit 0 after N matching messages. `--timeout SECONDS` SHALL end it: with exit 4 if `--count` was given and not reached, otherwise exit 0. When the agent closes the connection cleanly, as defined by `qmacp-transports`, `listen` SHALL exit 0, or exit 2 if `--count` was given and not reached. A failed connection SHALL exit 2.

#### Scenario: Count reached exits successfully
- **WHEN** `qmacp listen --count 2` receives three frames
- **THEN** it prints the first two and exits 0

#### Scenario: Timeout before count exits as timeout
- **WHEN** `qmacp listen --count 1 --timeout 1` receives no frame
- **THEN** it exits 4 after about one second

#### Scenario: Timeout without count exits successfully
- **WHEN** `qmacp listen --timeout 1` receives one frame
- **THEN** it prints that frame and exits 0 after about one second

#### Scenario: Agent close ends listen successfully
- **WHEN** `qmacp listen` has printed one frame and the agent then closes the connection cleanly
- **THEN** it exits 0

#### Scenario: Agent close before count is a failure
- **WHEN** `qmacp listen --count 3` has printed one frame and the agent then closes the connection cleanly
- **THEN** it exits 2 with the error on stderr

### Requirement: Listen can attach to a session first

`listen --attach SESSION_ID [--cwd PATH]` SHALL open the session before printing, using only the open methods the agent advertises, as defined by `qmacp-cli-contract`. Messages that arrive while the session opens SHALL be printed if they match. If opening fails, qmacp SHALL exit with the failure's exit code.

#### Scenario: Attached listen sees session updates
- **WHEN** a user runs `qmacp listen --attach s1 --method session/update --count 1` against an agent that advertises resume and sends a `session/update` for `s1` after `session/resume`
- **THEN** that frame is printed and the server received `session/resume` for `s1` first

### Requirement: Frames can be traced

The global `--trace PATH` SHALL append one NDJSON record per frame qmacp sends or receives, for any command. A record SHALL hold `conn`, `dir` (`"in"` for received, `"out"` for sent), `ts` (RFC 3339, UTC) and `frame` (the JSON frame). `--trace -` SHALL write to stderr. Trace output SHALL never go to stdout and SHALL never include transport header values.

#### Scenario: Trace records both directions
- **WHEN** a user runs `qmacp --trace t.ndjson call _x/m`
- **THEN** `t.ndjson` holds `out` records for `initialize` and `_x/m` and `in` records for both responses, in order

#### Scenario: Trace does not change stdout
- **WHEN** the same `call` runs with and without `--trace -`
- **THEN** stdout is identical

### Requirement: Trace records identify the connection and keep bad input

`conn` SHALL be `"agent"` for the connection to the agent and `"client"` for the listening side of `proxy` and `serve`. Under a WebSocket listener, a record SHALL add `n`, the number of the accepted client counting from 1. Received text that is not JSON SHALL be recorded with `raw` (the text as a string) in place of `frame`.

#### Scenario: Trace keeps a non-JSON line
- **WHEN** a spawned agent prints `starting...` on stdout and `--trace t.ndjson` is set
- **THEN** `t.ndjson` holds a record with `conn: "agent"`, `dir: "in"` and `raw: "starting..."`

#### Scenario: Serve trace marks the client side
- **WHEN** `qmacp --trace t.ndjson serve --script s.toml` answers one request on stdin and stdout
- **THEN** `t.ndjson` holds an `in` and an `out` record, both with `conn: "client"`

### Requirement: Extension notifications can be streamed as events

With `--extension-events`, every inbound `_`-prefixed notification SHALL also be emitted on the event stream (prompt, follow, exec, and library channel) as `{"type":"extension","method":M,"params":P}` with the method name as received. Notifications that qmacp already compacts keep their compact event too. Without the flag, the event stream SHALL be unchanged.

#### Scenario: Unknown extension notification reaches the follow stream
- **WHEN** `qmacp --extension-events follow s1` runs and the agent sends `_com.example/progress` with `{"pct":50}`
- **THEN** the stream includes `{"type":"extension","method":"_com.example/progress","params":{"pct":50}}`

#### Scenario: Extension events are off by default
- **WHEN** `qmacp follow s1` runs without the flag and the agent sends `_com.example/progress`
- **THEN** the stream has no event of type `extension`

### Requirement: Malformed inbound requests are always answered

When the agent sends a permission or elicitation request whose params cannot be parsed, qmacp SHALL answer that request id with JSON-RPC error `-32602` and continue processing later frames.

#### Scenario: Malformed permission request gets invalid params
- **WHEN** the agent sends `session/request_permission` with id 7 and params `{"sessionId": 1}`
- **THEN** qmacp replies to id 7 with error code -32602 and still answers the next valid permission request

### Requirement: Scripted responders answer agent-to-client requests

Repeated `--reply METHOD=JSON|@PATH` and `--reply-error METHOD=CODE[:MESSAGE]` SHALL answer inbound requests for METHOD with that result or error. METHOD SHALL be an exact name or a prefix ending in `*`. An exact name SHALL win over a prefix, and a longer prefix over a shorter one. A responder SHALL replace the built-in permission or elicitation handling for the methods it matches. A duplicate METHOD SHALL be a usage error.

#### Scenario: Custom client method is answered from a file
- **WHEN** a user runs `qmacp --reply '_workspace/query=@ws.json' prompt s1 hi` and the agent sends request `_workspace/query`
- **THEN** qmacp answers with the JSON from `ws.json` as the result

#### Scenario: Responder overrides permission policy
- **WHEN** a user runs `qmacp --reply-error 'session/request_permission=-32000:denied' prompt s1 hi` and the agent requests permission
- **THEN** qmacp answers with error -32000 `denied` instead of selecting an option

#### Scenario: Prefix responder answers a method family
- **WHEN** `--reply 'fs/*={"content":""}'` is set and the agent sends `fs/read_text_file`
- **THEN** qmacp answers with result `{"content":""}`

#### Scenario: Exact responder wins over a prefix
- **WHEN** `--reply 'fs/*={"content":""}'` and `--reply-error 'fs/write_text_file=-32000:read only'` are set and the agent sends `fs/write_text_file`
- **THEN** qmacp answers with error -32000

### Requirement: Reply values can use request fields

In a `--reply` result, a string exactly `"{params:POINTER}"` SHALL be replaced by the value at that JSON pointer in the request params, or `null` if absent, and a string exactly `"{id}"` by the request id. No other interpolation SHALL happen.

#### Scenario: Reply echoes a request field
- **WHEN** `--reply '_x/ask={"echo":"{params:/q}","note":"q={params:/q}"}'` is set and the agent sends `_x/ask` with params `{"q":7}`
- **THEN** qmacp answers with result `{"echo":7,"note":"q={params:/q}"}`

### Requirement: Unhandled requests are refused and reported

A request with no responder and no built-in handler SHALL get error `-32601`. qmacp SHALL also write one stderr diagnostic naming the method, unless `--quiet`.

#### Scenario: Unhandled client request still gets method not found
- **WHEN** the agent sends `fs/read_text_file` and no responder is configured
- **THEN** qmacp answers with error -32601

#### Scenario: Unhandled request is reported on stderr
- **WHEN** the same request arrives during `qmacp prompt s1 hi`
- **THEN** stderr holds a diagnostic naming `fs/read_text_file`, and stdout holds no line for it

### Requirement: Exec responders delegate to a local program

`--reply-exec METHOD=PROGRAM` SHALL run PROGRAM, split into arguments without a shell, once per matching request, with `{"method","params"}` on stdin. Exit 0 with one JSON value on stdout answers with that result. A non-zero exit, invalid JSON, or no exit within `--reply-timeout SECONDS` (integer 1–86400, default 30) SHALL answer `-32603` and emit a diagnostic. Runs for different requests can overlap, at most 8 at a time; further requests wait.

#### Scenario: Program output becomes the result
- **WHEN** `--reply-exec '_x/ask=jq -c .params'` is set and the agent sends `_x/ask` with params `{"q":1}`
- **THEN** qmacp answers that request with result `{"q":1}`

#### Scenario: Failing program yields internal error
- **WHEN** the configured program exits with status 2
- **THEN** qmacp answers the request with error -32603 and the command continues

#### Scenario: Slow program is cut off by the reply timeout
- **WHEN** `--reply-timeout 1 --reply-exec '_x/ask=sleep 30'` is set and the agent sends `_x/ask`
- **THEN** qmacp answers with error -32603 after about one second and the program is no longer running

#### Scenario: Two requests run their programs at the same time
- **WHEN** `--reply-exec` names a program that waits one second and then prints `null`, and the agent sends two matching requests together
- **THEN** both are answered within about one second, not two
