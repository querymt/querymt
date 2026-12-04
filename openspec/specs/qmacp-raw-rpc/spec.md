# qmacp-raw-rpc Specification

## Purpose

Lets a user send any ACP request or notification with any params and `_meta`, and control the initialize handshake, without qmacp knowing the method or extension at compile time.

## Requirements

### Requirement: Call sends an arbitrary request verbatim

`qmacp call METHOD [PARAMS]` SHALL initialize the connection, then send one JSON-RPC request whose `method` is METHOD exactly as given. qmacp SHALL NOT add or strip a `_` prefix. Standard methods such as `session/list` SHALL be accepted. Params SHALL default to `{}` when none are given.

#### Scenario: Custom extension method is sent unchanged
- **WHEN** a user runs `qmacp call _com.example/workspace/buffers '{"language":"rust"}'`
- **THEN** the server receives method `_com.example/workspace/buffers` with params `{"language":"rust"}`

#### Scenario: Method without underscore is not rewritten
- **WHEN** a user runs `qmacp call session/list`
- **THEN** the server receives method `session/list` with params `{}`

### Requirement: Call prints the result verbatim

On success, `call` SHALL print the JSON-RPC `result` value verbatim, as defined by `qmacp-cli-contract`, as one JSON line (or indented with `--pretty`), and exit 0. It SHALL NOT add `ok` or unwrap any field. A JSON-RPC error SHALL be reported as defined by the CLI contract, with exit 3.

#### Scenario: Result fields named ok and data are untouched
- **WHEN** the server answers a `call` with `{"data": 1, "ok": false}`
- **THEN** stdout is exactly `{"data":1,"ok":false}` and the exit status is 0

#### Scenario: Non-object results are printed as-is
- **WHEN** the server answers a `call` with `null`
- **THEN** stdout is `null` and the exit status is 0

### Requirement: Notify sends an arbitrary notification

`qmacp notify METHOD [PARAMS]` SHALL initialize the connection and send one JSON-RPC notification with no `id`. It SHALL print `{"ok": true, "method": METHOD, "notificationState": "sent"}` once the frame is flushed, and exit 0. This confirms the write only, not handling by the peer.

#### Scenario: Notification has no id and gets a write receipt
- **WHEN** a user runs `qmacp notify _com.example/file_opened '{"path":"/a"}'`
- **THEN** the server receives a frame with method `_com.example/file_opened`, params `{"path":"/a"}` and no `id`, and stdout reports `notificationState: "sent"`

### Requirement: Params can be given in several forms

PARAMS SHALL accept inline JSON, `@PATH` to read a JSON file, or `-` to read JSON from stdin. Instead of PARAMS, repeated `--param KEY=VALUE` (string) and `--param KEY:=JSON` (typed) SHALL build an object. A KEY written `a[b][c]` SHALL nest; dots and slashes in a KEY SHALL be literal. Mixing PARAMS with `--param`, a duplicate key, a key used both as a value and as a parent, or invalid JSON SHALL be a usage error (exit 1) with nothing sent.

#### Scenario: Param flags build a typed object
- **WHEN** a user runs `qmacp call _x/m --param session_id=s1 --param limit:=5 --param 'filter[pinned]:=true'`
- **THEN** the server receives params `{"session_id":"s1","limit":5,"filter":{"pinned":true}}`

#### Scenario: Dotted param key stays one key
- **WHEN** a user runs `qmacp call _x/m --param com.example/workspace:=true`
- **THEN** the server receives params `{"com.example/workspace":true}`

#### Scenario: Params from a file
- **WHEN** a user runs `qmacp call _x/m @req.json` and `req.json` holds `[1,2]`
- **THEN** the server receives params `[1,2]`

#### Scenario: Invalid params JSON is rejected before connecting
- **WHEN** a user runs `qmacp call _x/m '{bad'`
- **THEN** qmacp exits 1 and sends no request

### Requirement: Meta is merged into outbound messages

The global `--meta JSON|@PATH` SHALL take a JSON object and deep-merge it into the params `_meta` of every request and notification qmacp sends, including `initialize`. On a leaf conflict, values qmacp itself generates SHALL win. A value that is not an object SHALL exit 1 before connecting. A message whose params are not an object SHALL exit 1 before that message is sent. Frames that `pipe` and `proxy` pass on SHALL NOT be changed.

#### Scenario: Meta is added to a raw call
- **WHEN** a user runs `qmacp --meta '{"traceparent":"00-abc-01"}' call _x/m '{"a":1}'`
- **THEN** the server receives params `{"a":1,"_meta":{"traceparent":"00-abc-01"}}`

#### Scenario: Meta reaches initialize
- **WHEN** a user runs `qmacp --meta '{"traceparent":"00-abc-01"}' caps`
- **THEN** the `initialize` request params carry `_meta.traceparent` equal to `00-abc-01`

#### Scenario: Meta from a file
- **WHEN** `meta.json` holds `{"k":1}` and a user runs `qmacp --meta @meta.json call _x/m`
- **THEN** the server receives params `{"_meta":{"k":1}}`

#### Scenario: Meta merges with qmacp-generated session filters
- **WHEN** a user runs `qmacp --meta '{"querymt":{"tag":"x"}}' sessions --pinned`
- **THEN** the `session/list` params `_meta.querymt` holds both `tag: "x"` and the qmacp-generated `sessionFilters`

#### Scenario: Meta with array params is a usage error
- **WHEN** a user runs `qmacp --meta '{"k":1}' call _x/m '[1]'`
- **THEN** qmacp exits 1 and sends no `_x/m` request

### Requirement: Request timeout is configurable

The global `--request-timeout SECONDS` (integer 1–86400, default 30) SHALL set how long qmacp waits for each request's response. A command's own `--timeout` SHALL keep its meaning as that command's overall deadline, and the `session/prompt` request sent by `prompt` SHALL keep following `prompt --timeout`. Zero, a value out of range or a non-integer SHALL be a usage error.

#### Scenario: Call honours a custom timeout
- **WHEN** a user runs `qmacp --request-timeout 2 call _x/slow` against a server that never answers
- **THEN** qmacp exits 4 after about 2 seconds

#### Scenario: Request timeout of zero is rejected
- **WHEN** a user runs `qmacp --request-timeout 0 caps`
- **THEN** qmacp exits 1 without connecting

### Requirement: The initialize handshake can be customized

`--client-capabilities JSON|@PATH` SHALL replace the advertised client capabilities object. Repeated `--advertise KEY=JSON` SHALL set `clientCapabilities._meta[KEY]`. `--client-name` and `--client-version` SHALL override `clientInfo`. Without these flags the handshake SHALL stay as today. A non-object capabilities value SHALL be a usage error.

#### Scenario: Advertised extension appears in initialize
- **WHEN** a user runs `qmacp --advertise 'com.example/workspace=true' caps`
- **THEN** the `initialize` request carries `clientCapabilities._meta["com.example/workspace"] = true` and keeps the default capabilities

#### Scenario: Default handshake is unchanged
- **WHEN** a user runs `qmacp caps` with no handshake flags
- **THEN** the `initialize` request advertises the same protocol version, client capabilities and client info as before this change

#### Scenario: Client capabilities are replaced wholesale
- **WHEN** a user runs `qmacp --client-capabilities '{"terminal":true}' caps`
- **THEN** the `initialize` request's `clientCapabilities` is exactly `{"terminal":true}`

### Requirement: The protocol version can be requested

`--protocol-version N` (integer 0–65535, default 1) SHALL set `protocolVersion` in the `initialize` request. qmacp SHALL NOT refuse an agent that answers with a different version. A value out of range or a non-integer SHALL be a usage error.

#### Scenario: Requested protocol version is sent
- **WHEN** a user runs `qmacp --protocol-version 2 caps --raw` against an agent that answers with `protocolVersion: 1`
- **THEN** the `initialize` request carries `protocolVersion: 2`, stdout shows `protocolVersion: 1`, and the exit status is 0

### Requirement: Caps can print the raw initialize result

`caps --raw` SHALL send `initialize` and no other request, and print its result verbatim, without `ok`. Fields that qmacp does not know, including `_meta`, SHALL be kept.

#### Scenario: Caps raw prints the initialize result
- **WHEN** the agent's initialize result holds `agentCapabilities._meta = {"com.example/workspace": true}` and a user runs `qmacp caps --raw`
- **THEN** stdout is that result with the `_meta` entry present, and the agent receives no `_querymt/capabilities` request

### Requirement: Authentication can run after initialize

`--authenticate METHOD_ID` SHALL send ACP `authenticate` with that method ID after `initialize` and before the command's own requests. If the method ID is not among the agent's advertised `authMethods`, qmacp SHALL exit 1 without sending `authenticate`. An authentication error SHALL exit 3 with nothing else sent.

#### Scenario: Authenticate precedes the command
- **WHEN** the agent advertises auth method `token` and a user runs `qmacp --authenticate token call _x/m`
- **THEN** the server receives `initialize`, then `authenticate` with `methodId: "token"`, then `_x/m`

#### Scenario: Unknown auth method is rejected locally
- **WHEN** the agent advertises no auth methods and a user runs `qmacp --authenticate token caps`
- **THEN** qmacp exits 1 and sends no `authenticate` request
