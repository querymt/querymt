# Demo 4: Wireshark and tape

See what an ACP client sends to an agent, then replay one captured turn
without contacting a provider. Run from the repository root after
[setup](../README.md), with all four agents available and Claude signed in:

```sh
demos/qmacp/04-wireshark/run.sh
demos/qmacp/record.sh 04-wireshark
asciinema play target/qmacp-demos/04-wireshark.cast
```

Recording repeats the demo, including one short Claude model call. QueryMT
serves only the capability and raw-frame steps; it does not call a model.
On Linux, install Bubblewrap (`bwrap`) from your distribution; macOS uses
`sandbox-exec`.
The script exits before prompting if it cannot isolate replay from the network.

## Commands shown

1. `qmacp --agent @AGENT caps --raw` for `qmt`, `claude`, `codex`, and
   `opencode`. The table shows protocol version, reported name/version,
   `loadSession`, session capabilities, auth method IDs, and `_meta` keys.
2. Send `session/new {"cwd":"ABSOLUTE_FIXTURE_PATH","mcpServers":[]}` on
   stdin to `qmacp --agent @qmt pipe --init --rpc`. The display shows the request
   with its path hidden, plus selected response fields. It omits profile labels
   and other local metadata. `pipe.out` keeps the raw responses.
3. Run `qmacp --trace "$TAPE" --agent @claude proxy --listen ws://127.0.0.1:0`.
   Read the bound WebSocket address from the `listening` line on stderr.
   `qmacp --agent "$url" --permission reject-once prompt --new --cwd "$PWD"`
   sends one read-only question from the fixture directory. The script stops
   the proxy and groups the tape by connection, direction and method.
4. Convert with `node tape2script.mjs "$TAPE" > tape.toml` from this demo's
   directory, or use its full path. In the network-isolated process, replay
   with `qmacp --no-config --spawn "qmacp serve --script '$SCRIPT'" --permission
   reject-once prompt --new --cwd "$PWD"` and the same question. `cmp` checks
   the two nonempty `done` answers byte for byte.

`PASS` also requires four matrix rows, a successful raw RPC, and records in
both directions on both connections. Results are in
`target/qmacp-demos/04-wireshark/` by default, including `matrix.json`,
`tape.ndjson`, `tape-summary.json`, `tape.toml`, `live.txt`, and `replay.txt`.
A new run clears the previous output directory because qmacp appends to traces.

## Editor variant

With `@claude` configured for qmacp, set the editor's ACP agent command to:

```sh
qmacp --trace FILE --agent @claude proxy
```

With no `--listen`, the editor talks stdio to the proxy; the proxy forwards
frames without answering them. Use a fresh `FILE` for each recording. Do not
share a raw trace or cast without inspecting it: model text, file paths and
authentication status can include private data. No credentials are needed to
replay the converted fixture.

## What conversion preserves

The converter takes the agent-side frames for one connection (the first
initialize by default, or select `--conn N`), pairs replies by JSON-RPC ID,
and writes `qmacp serve` rules in request order. Rules match session ID and
first prompt-text block when present, not the working directory. Notifications
keep their JSON contents; callbacks are reissued with new IDs. Null members
that TOML cannot represent are dropped and counted. Unanswered requests
become `no_reply`, and the first rule wins when method and match are identical.

This is a deterministic fixture, not a byte-for-byte transport replay or a
sandbox. It does not preserve timing, overlapping request behavior, callback
answers, cross-connection state, or the relative ordering of notifications and
callbacks. It cannot reproduce a different prompt, a filesystem effect, or
actual authentication; replay uses the recorded result instead.
