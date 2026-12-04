# Observe and respond

Use `listen` to see what an agent sends and responders to answer what it asks.
Global flags come before the subcommand. Details of every flag are in the
README section "Observe and respond".

```sh
qmacp --quiet listen --method '_com.example/*' --count 3 --timeout 60
qmacp --quiet listen --match '/params/sessionId="s2"' --method session/update --count 1
qmacp --quiet listen --attach s1 --method session/update --timeout 30
qmacp --quiet --trace t.ndjson call _x/m
qmacp --quiet --extension-events follow s1
qmacp --quiet --reply '_workspace/query=@ws.json' prompt s1 'hi'
qmacp --quiet --reply 'fs/*={"content":""}' --reply-error 'fs/write_text_file=-32000:read only' prompt s1 'hi'
qmacp --quiet --reply '_x/ask={"echo":"{params:/q}"}' prompt s1 'hi'
qmacp --quiet --reply-exec '_x/ask=jq -c .params' --reply-timeout 10 prompt s1 'hi'
qmacp --quiet --permission ask prompt s1 'hi'
```

## listen

- Prints each matching inbound request or notification verbatim, one line each,
  never a response to its own requests. No message is dropped.
- Filters: `--method` (exact or trailing `*`, repeatable), `--match POINTER=JSON`
  (repeatable, all must match).
- Ends: `--count N` -> exit 0; `--timeout SECS` -> exit 4 if the count was not
  reached or setup was still running, else 0 (the timeout also bounds
  `initialize` and `--attach`); clean agent close -> 0, or 2 before the count;
  lost connection -> 2. Errors are on stderr; stdout holds only frames.
- It still answers requests by the usual rules, so an unhandled request gets
  `-32601` after being printed.
- Use `--attach SESSION` to see a session's updates on an agent that has no
  `follow` support.

## trace and extension events

- `--trace PATH|-` records every frame in both directions as
  `{"conn","dir","ts","frame"}` (`raw` for non-JSON text). `-` is stderr.
- `--extension-events` adds `{"type":"extension",...}` events for `_`
  notifications to `prompt`, `follow` and `exec` streams.

## Responders

- `--reply METHOD=JSON|@PATH`, `--reply-error METHOD=CODE[:MESSAGE]`,
  `--reply-exec METHOD=PROGRAM` (with `--reply-timeout`). METHOD is exact or ends
  in `*`; exact beats prefix, a longer prefix beats a shorter one; a METHOD used
  twice exits 1.
- A responder overrides the built-in permission and elicitation handling for its
  methods.
- `"{params:/pointer}"` and `"{id}"` in a `--reply` result are replaced when they
  are the whole string.
- Unhandled requests get `-32601` and one stderr line naming the method.
- **Security:** `--reply-exec` runs a local program for requests the agent
  controls. No shell, at most 8 at once, killed at the timeout; still, give it
  only programs that treat stdin as untrusted.

## --permission ask

Prompts on the terminal for each permission request; a number selects, empty
cancels. No terminal: exit 1, nothing sent. An explicit
`--reply*` for `session/request_permission` wins. Unattended runs should use
`allow-once`, `reject-once` or `cancel` instead.
