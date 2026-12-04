# Raw RPC

Use `call` and `notify` for a method qmacp has no command for: a custom
extension, a standard ACP method, or an agent that is not QueryMT. Global flags
come before the subcommand. The method is sent exactly as written.

```sh
qmacp --quiet call _com.example/workspace/buffers '{"language":"rust"}'
qmacp --quiet call session/list
qmacp --quiet call _x/m --param session_id=s1 --param limit:=5 --param 'filter[pinned]:=true'
qmacp --quiet call _x/m @request.json
qmacp --quiet notify _com.example/file_opened '{"path":"/a"}'
```

## call and notify

- `call` prints the `result` value as one JSON line. There is no `ok` field and
  nothing is unwrapped, so a result `{"data":1,"ok":false}` is printed as is.
  Success is exit 0.
- Errors: exit 3 with `rpcError` for a JSON-RPC error, `kind: "unsupported"`
  for `-32601`; exit 4 on timeout; exit 2 when the connection is lost.
- `notify` prints `{"ok":true,"method":…,"notificationState":"sent"}`: the frame
  was written, not handled.

## Params

Inline JSON, `@PATH` or `-` (stdin); default `{}`. Or `--param KEY=VALUE`
(string), `--param KEY:=JSON` (typed), with `a[b][c]` nesting; dots and slashes
in a key stay literal. Do not mix the forms. Everything is checked before
connecting; a bad value exits 1 and sends nothing. Inside `exec`, quote JSON
with double quotes and escape `\"`.

## Meta and timeouts

```sh
qmacp --quiet --meta '{"traceparent":"00-abc-01"}' --request-timeout 60 call _x/slow
```

`--meta` (object, inline or `@PATH`) is deep-merged into every request's and
notification's `_meta`, `initialize` included; qmacp's own values win.
`--request-timeout SECS` (1-86400, default 30) bounds each response.

## Handshake

```sh
qmacp --quiet --advertise 'com.example/workspace=true' --client-name my-tool caps --raw
qmacp --quiet --protocol-version 2 --authenticate token call _x/m
```

`--protocol-version`, `--client-capabilities` (replaces the default
capabilities), `--advertise KEY=JSON`, `--client-name`, `--client-version` and
`--authenticate METHOD_ID` change `initialize`. `caps --raw` prints the
`initialize` result verbatim and sends nothing else; use it to see which
extensions an agent advertises in `_meta`.
