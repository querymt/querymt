# Design: Session terminals

## Context

### Where a session runs and how clients reach it

- A client (QueryMT Desktop, the web build, `qmacp`) speaks ACP to one `qmtcode`, over stdio or WebSocket. Extension methods are dispatched by `crates/agent-runtime/src/agent/handle/ext.rs` `ext_method_handler` and advertised by `LocalAgentHandle::handle_ext_capabilities` (`crates/agent-runtime/src/control/capabilities.rs` `CapabilitiesInfo`: `methods`, `notifications`, versioned feature fields such as `mesh_access_version`).
- Notifications reach one connection through its bridge: `crates/agent-runtime/src/acp/client_bridge.rs` `ClientBridgeSender::notify_ext`. Notification names are constants in `crates/agent-runtime/src/acp/shared.rs` (`QMT_NOTIFICATION_*`).
- A session is either hosted by this `qmtcode` or hosted by a mesh peer and attached. `crates/agent-runtime/src/agent/remote/actor_ref.rs` `SessionActorRef::{Local, Remote}` hides the difference for session operations. The attaching agent keeps a local copy of a remote session's events (`openspec/specs/remote-session-sync`).
- The node that hosts a session is where its workspace lives. The session's working directory is the runtime `cwd` (`SessionActor` runtime, `Option<PathBuf>`). For worktree sessions it is the managed worktree.

### What already authorizes a shell

- **Mesh grants** (`crates/querymt-remote/src/peer_access.rs`):
  - `PeerGrant::{None, Full, Custom { sessions, filesystem, shell, providers }}`;
  - `PeerGrant::allows_shell(SharingProtocol)`, with `Shell ⇒ Filesystem ⇒ Sessions` enforced by `PeerGrant::validate`.
  - The `add-mesh-peer-access` change defines Shell as "allows the unsandboxed shell".
- **Inbound mesh routing** (`crates/querymt-remote/src/mesh_ingress/router.rs`):
  - `InboundRouter::register` installs a route with an `InboundAccess` level;
  - `InboundAccess::permits` checks it against the caller's effective grant and rechecks it after the handler runs;
  - `PeerRequest` carries the authenticated peer and its grant.
- **Session routes** (`crates/agent-runtime/src/agent/remote/remote_actor_impl.rs`): `register_session_routes`, `route`, `ask_local` and the `CallTimeouts` constants are the pattern for adding guarded session operations.
- **Live revocation** (`crates/agent-runtime/src/agent/remote/event_forwarder.rs`): `PeerSubscription::is_current` stops a peer's event stream when a `PolicyChange` removes its Sessions grant. Terminals need the same check for Shell.
- **Callbacks into the attaching agent** (`remote_actor_impl.rs` `register_session_relay`): accepts relay messages only from the owner peer chosen at attachment time, at `InboundAccess::Identity`. Terminal output uses the same shape.
- **Tool policy** (`openspec/specs/tool-approval`, `crates/agent-runtime/src/agent/execution/tool_calls.rs` `restricted_mesh_tool`):
  - governs calls the model makes: approval lists, hooks, `tool_config.deny`;
  - is not consulted for a user's terminal (D4).
- **Process handling** (`crates/agent-services/src/tools/builtins/shell.rs`): `ShellTool` already uses `setsid` and kills the process group on drop. Terminal children follow the same rule (D7).

### Desktop

- `querymt-gpui` (`crates/querymt-gpui/knowledge/ui.md`, `sessions.md`):
  - `SessionPane` shows one session;
  - `OpenSession` holds the agent `Link`;
  - `AgentsStore::on_incoming` routes notifications;
  - all connections reconnect with generations (`agent-connection.md`).
- The web build is `wasm32-unknown-unknown`. It can only open WebSockets, which is enough here because the PTY is always on the server.
- The ACP `initialize` request sends `"terminal": false` (`crates/querymt-gpui/src/store.rs`, in `AgentsStore::connect`). That flag is ACP's client-side terminal capability and is unrelated to this change.

## Goals / Non-Goals

**Goals:**

- A terminal per session that runs where the session runs, reachable from Desktop (native and web) and `qmacp`.
- One authorization model: the host owner's ACP clients and mesh peers with the Shell grant.
- Reattach from any client at any time and see the current screen.
- No delivery problem can stall the shell.

**Non-Goals:** see the proposal. In particular, the model gets no access, terminals don't survive a restart, and Windows hosts are out of scope.

## Decisions

### D1. A terminal is owned by the session's host and addressed by session and terminal ID

```mermaid
flowchart LR
    subgraph UI machine
      GPUI[Desktop / web] -- ACP --> A[attaching qmtcode]
      Q[qmacp] -- ACP --> A
    end
    subgraph Session host
      H[host qmtcode] --> T[TerminalHost]
      T --> P1[PTY: shell in session cwd]
    end
    A -- "mesh routes (Shell grant)" --> H
    H -- "terminal relay callbacks" --> A
```

- Each terminal has a UUID `terminal_id` minted by the host and is bound to exactly one `session_id`. Every ACP request carries both IDs. The attaching agent routes by `session_id`, as it does for other session operations: a local session goes to its own `TerminalHost`, a remote one goes over the mesh to the owner.
- If `qmtcode` hosts the session itself, the terminal is local to that `qmtcode`. That holds even when Desktop is on another machine connected over WebSocket. "Remote" always means remote from the UI and local to the session.
- Terminals live in a node-level `TerminalHost` service, not in `SessionActor`:
  - A session actor can be busy with a turn (its mailbox serializes turns). It can also be unloaded while idle. Neither may block or kill a shell.
  - `TerminalHost` checks that the session exists and resolves its `cwd` when a terminal opens. It also subscribes to session deletion.
- **Why both IDs and not only `terminal_id`:** the attaching agent needs `session_id` to find the owner node without keeping a global terminal index, and the host checks that the pair matches. A guessed `terminal_id` under another session is refused.
- **Why a terminal limit per session rather than exactly one:** the wire is ID-addressed either way. `[terminal] max_per_session = 1` turns this into the single-terminal model without a protocol change. Open question Q1 is whether the default should be 1.

### D2. The host keeps the screen; resync replays a generated screen

- Each terminal has a terminal state model on the host. It is fed every byte the PTY produces, independently of clients.
- Output is addressed by **offset**: the count of PTY output bytes since the terminal started (`u64`). Each output chunk carries the offset of its first byte.
- The host keeps a bounded **replay buffer** of recent raw output (256 KiB per terminal, not configurable in this change).
- `attach(since)` behaves as follows:
  - **Without `since`, or with an offset older than the replay buffer:** the reply contains a **resync**. That is a byte sequence which, fed into a freshly reset emulator, reproduces the current screen: cursor, modes, alternate screen, colours, and up to `scrollback_lines` of scrollback. It comes with the offset it corresponds to. Live output continues from that offset.
  - **With an offset inside the buffer:** the missing bytes are sent, then live output.

Clients therefore implement exactly one operation: "reset the emulator if told to, then feed bytes in offset order". The same model serves the GPUI panel and the plain-text `read` (D6). `qmacp` never attaches (D10).

**Alternatives considered:**

- **Replay a raw byte ring only.** This breaks full-screen programs (vim, htop) whenever the ring has wrapped, and grows without bound otherwise.
- **Send structured cell grids.** Every client would then need a second, non-VT code path, and the wire format would grow.

### D3. Delivery never blocks the shell

- The host reads the PTY continuously into the state model and replay buffer. It never waits for an attached client.
- Each attachment has a send window of 1 MiB of unacknowledged output. An attachment that exceeds it is marked **lagged**: the host stops sending to it and sends one `lagged` marker. The client re-attaches with its last offset and gets either the missing bytes or a resync. Other attachments are unaffected.
- **Over ACP**, a lagged connection receives `querymt/terminal/output` with `resync` on its next attach. Desktop does this automatically.
- **Over the mesh:**
  - The host sends `TerminalOutput { session_id, terminal_id, offset, data, eof }` batches to a per-attachment `TerminalRelayActor` on the attaching agent. Batches flush after 8 ms or 32 KiB, whichever comes first.
  - The relay is registered like `register_session_relay`: it accepts messages only from the owner peer and only for its session and terminal.
  - The relay orders batches by offset and drops duplicates (an offset below what it has already delivered). This is the guarantee `remote-stream-relay` gives provider streams, but keyed by byte offset instead of a sequence number.
  - A gap still unfilled after 2 s, or more than 64 held batches, does not fail the stream. The relay re-attaches from its last delivered offset, which yields the missing bytes or a resync.
- **Input** is a request with a `seq` scoped to one **input stream**, which is one client connection writing to one terminal. Input does not need an attachment, so a one-shot `qmacp terminal send` works. The host applies input in `seq` order and acknowledges it. A retried `seq` that was already applied is acknowledged without writing again, so a retry after an unclear send failure cannot type a command twice. One request carries at most 64 KiB.
- Across the mesh, the attaching agent mints a `stream` UUID per (connection, terminal) and forwards it with `seq`. The host keys deduplication by (requester, `stream`) and forgets a stream after 10 minutes without input.

### D4. Authority: owner clients, peers by Shell grant, tool policy untouched

There are two kinds of requester:

- **Local:** any ACP connection to this `qmtcode`. It has the host owner's authority, as for every other ACP operation until ACP authentication exists. It may open, list, attach to and close every terminal on the host, including those opened by peers.
- **Peer(NodeId):** a mesh peer that reached the host through a guarded route. It may open terminals only if its current effective grant allows Shell (`PeerGrant::allows_shell(SharingProtocol::V1)`: Full, or Custom with Shell On). It may list, attach to, write to, resize and close only terminals it opened itself.

**Routing:**

- A new `InboundAccess::Shell` variant is added in `querymt-remote`. `permits` maps it to `grant.allows_shell(protocol)`. The terminal routes are registered with it, so the existing ingress check and post-handler recheck apply.
- This is the only `querymt-remote` API change. No variant is accepted under `SharingProtocol::Legacy`, because a legacy host has no terminal routes to call.

**Revocation:**

- `TerminalHost` subscribes to `GrantStore` policy changes (the mechanism `PeerSubscription` uses).
- When a peer loses Shell (grant edit, default change, last LAN connection closing, trust token expiry), every terminal that peer opened is closed (D7) and its attachments get `exited` with reason `access_revoked`.
- These terminals are closed, not just detached: a shell nobody may reach anymore would keep running with no owner.

**What does not apply:**

- `permissions.ask`, `always_ask`, pre-tool hooks and `tool_config.deny` govern tool calls the model makes. A terminal is the user typing, so none of them apply.
- A host owner who wants no terminals at all sets `[terminal] enabled = false`.
- No mesh approval prompt is added, in line with the mesh-peer-access rule that standing grants add no per-request prompts.

**Alternative considered:** a new `terminal` toggle in Custom grants. Rejected because Shell already means "may run arbitrary commands as the host user". An interactive shell grants nothing beyond that, and a second toggle would let owners believe one is safer than the other.

### D5. Mesh routes on the host, relay on the attaching agent

| Wire message | Access | Timeouts | Notes |
|---|---|---|---|
| `TerminalOpen { session_id, cols, rows }` | Shell | 10 s / 30 s | Fails if the session is unknown, has no `cwd` or a limit is reached. |
| `TerminalList { session_id }` | Shell | `READ` | Peers see only their own terminals. |
| `TerminalAttach { session_id, terminal_id, since, relay }` | Shell | 3 s / 10 s | `relay` is the remote ref of the caller's `TerminalRelayActor`. |
| `TerminalDetach { session_id, terminal_id, relay }` | Shell | `CONTROL` | |
| `TerminalInput { session_id, terminal_id, stream, seq, data }` | Shell | 3 s / 10 s | Ordered per input stream (D3). |
| `TerminalResize { session_id, terminal_id, cols, rows }` | Shell | `CONTROL` | |
| `TerminalRead { session_id, terminal_id, mode, since }` | Shell | `READ` | Never waits for output. |
| `TerminalClose { session_id, terminal_id }` | Shell | `CONTROL` | |
| `TerminalOutput` / `TerminalExited` / `TerminalsChanged` → relay | Identity, owner-only | tell | Like `RelayedEvent`. |

- Routes are registered next to `register_session_routes`, in a new `register_terminal_routes(router, terminal_host)` behind `cfg(feature = "remote")`. The `local` closure attaches the authenticated `PeerRequest` and never copies authority from the payload.
- An older owner without the routes answers with an unknown-message error. The attaching agent reports it to the client as `terminal_unsupported` and does not fall back to anything.

### D6. ACP surface

The methods are listed in `CapabilitiesInfo.methods`, gated by `session_terminals_version: 1`. Notification names go in `notifications`. All bytes are base64 in JSON.

| Method | Params | Result |
|---|---|---|
| `querymt/terminal/open` | `sessionId`, `cols`, `rows` | `terminal` (summary), `attach` (as for attach) |
| `querymt/terminal/list` | `sessionId` | `terminals: [summary]` |
| `querymt/terminal/attach` | `sessionId`, `terminalId`, `since?` | `offset`, `resync?` (base64), `cols`, `rows`, `state` |
| `querymt/terminal/detach` | `sessionId`, `terminalId` | `{}` |
| `querymt/terminal/input` | `sessionId`, `terminalId`, `seq`, `data` | `{ applied: seq }` |
| `querymt/terminal/resize` | `sessionId`, `terminalId`, `cols`, `rows` | `{}` |
| `querymt/terminal/read` | `sessionId`, `terminalId`, `mode: "screen" \| "scrollback" \| "output"`, `since?` (output only) | screen/scrollback: `text`, `offset`, `cursor`, `state`; output: `data` (base64), `from`, `offset`, `truncated`, `state` |
| `querymt/terminal/close` | `sessionId`, `terminalId` | `{ exit }` once the process group is gone |

- **Terminal summary:** `terminalId`, `sessionId`, `title`, `cwd`, `node` (`{ id, label, local }`), `state` (`running` / `exited`), `exit` (`{ code?, signal?, reason }`), `cols`, `rows`, `createdAt`, `attachedClients`, `openedBy` (`local` or a peer ID; peers see only `self`).
- **Notifications:**
  - `querymt/terminal/output { sessionId, terminalId, offset, data, resync? }`: sent only to connections attached to that terminal.
  - `querymt/terminal/exited { sessionId, terminalId, exit }`
  - `querymt/terminal/changed { sessionId }`: sent to every connection that has the session open, when a terminal opens, closes or changes title.
- **Errors** use the existing ACP error with `data.code`: `terminal_disabled`, `terminal_unsupported`, `session_not_found`, `no_workspace`, `terminal_not_found`, `terminal_limit`, `access_denied`, `invalid_size`, `input_too_large`, `spawn_failed`.
- A connection is attached to a terminal from a successful `open` or `attach` until `detach`, terminal exit or connection close. Closing an ACP connection detaches all its attachments but never closes terminals.
- Attachment only controls output notifications. `input`, `resize`, `read`, `list` and `close` work without it, which is what lets one-shot clients drive a terminal.

**Naming:** the methods use the `querymt/terminal/` prefix, and clients may send them with a leading `_`, as for other QueryMT methods. They are deliberately distinct from ACP's `terminal/*` client methods (non-goal).

**Size semantics:** the most recent `open`, `attach` or `resize` from any attachment sets the PTY size (latest wins), and the host sends `SIGWINCH` through the PTY. Other attachments render at that size and clip or pad. Open question Q2 is whether "smallest attached" is preferable.

### D7. Process lifecycle

- **Spawn:**
  - the shell is `[terminal] shell` when set; otherwise the host user's `$SHELL` as an interactive login shell; otherwise `/bin/sh`;
  - it runs on a new PTY, in a new session (`setsid`) with the PTY as its controlling terminal;
  - the working directory is the session `cwd`;
  - the environment is the `qmtcode` environment plus `TERM=xterm-256color`, `COLORTERM=truecolor`, `QMT_SESSION_ID=<session_id>` and `QMT_TERMINAL_ID=<terminal_id>`.
- **The shell exits:** the terminal becomes `exited` with the code or signal. It stays listable and attachable (its final screen) for 10 minutes, or until it is closed, and is then removed.
- **Close:**
  1. `SIGHUP` to the process group;
  2. after 2 s, `SIGKILL` to the process group;
  3. the reply is sent after the leader is reaped.
- **Detached timeout:** a running terminal with no attachment for `detached_timeout_secs` is closed (0 disables this).
- **Session deleted:** its terminals are closed. Archiving or closing (unloading) a session does not close them.
- **`qmtcode` shutdown:** every terminal is closed through the same steps, inside the existing shutdown sequence (`crates/agent-runtime/src/acp/shutdown.rs`).
- **Platforms:** on Windows hosts `TerminalHost` is not compiled. The capability is not advertised, and the methods answer `terminal_unsupported`.

### D8. Configuration

The top-level `[terminal]` table is accepted by single (`crates/agent-runtime/src/config/single.rs` `SingleAgentConfig`) and quorum (`quorum.rs`) configs, next to `mesh`. It uses `deny_unknown_fields` and has a JsonSchema entry. Keys, limits and errors are in the spec (`session-terminals`: "Terminal configuration table", "Terminal enable and shell keys" and "Terminal limit keys"). Values are read at startup; changing them needs a restart, like `[mesh]`.

### D9. Emulator and Desktop rendering

- **Emulator choice.** Task 1 is a spike that picks one terminal emulator crate for both the host state model and Desktop. It must:
  - be under a licence compatible with MIT (Apache-2.0 or MIT; GPL crates such as Zed's `terminal` are out);
  - parse xterm sequences, including the alternate screen, bracketed paste, application cursor keys, 256 and true colour, and OSC 0/2 titles;
  - expose the grid with scrollback;
  - build for `wasm32-unknown-unknown` with its PTY/event-loop parts disabled.

  `alacritty_terminal` (Apache-2.0) is the first candidate; the spike checks its wasm build. If no single crate satisfies both sides, the host may use one crate and Desktop another, as long as both pass the shared resync conformance test (task 2.4).
- **Generating the resync** (D2) is QueryMT code: it walks the grid and writes SGR, cursor and mode sequences. It is tested by round-trip: feed a recorded session into emulator A, generate the resync, feed that into a fresh emulator B, and compare the grids.
- **Desktop:**
  - a new `TerminalPanel` view on the session page, below the transcript, holding one `TerminalView` per tab;
  - `TerminalView` keeps the client emulator and paints cells with the theme's mono font (`kit::mono_px`) and a 16-colour ANSI palette taken from the theme, with a built-in default where the theme has none;
  - keys are translated into xterm byte sequences.

  The panel's state is per `OpenSession`, so switching sessions shows that session's terminals, and returning re-attaches.
- **Key routing.** While a terminal has focus, it receives every key except:
  - the panel toggle (Ctrl+\`);
  - copy and paste: Cmd+C/V on macOS; Ctrl+Shift+C/V on Linux and Windows;
  - Cmd shortcuts on macOS.

  On Linux and Windows, Ctrl+letter goes to the shell (Ctrl+F is readline's forward-char), so app-wide Ctrl bindings, including `FindInSession`, do not fire while the terminal is focused.

### D10. qmacp

`qmacp` is a non-blocking CLI for scripts and agents, so its terminal commands are one request, one JSON answer, exit. New `terminal` subcommands (`open`, `list`, `send`, `read`, `output`, `close`) sit next to `mesh` in `crates/qmacp/src/commands.rs`, implemented in a new `crates/qmacp/src/terminal.rs`. Each one checks the advertised capability before sending, like `mesh::require_capability`.

- **No interactive `attach`:** no raw mode, no stdin forwarding, no waiting on output notifications. A person who wants an interactive shell uses Desktop or the web build.
- **`send`** uses `input` without attaching (D3). It prints the acknowledgement and the offset at acknowledgement time, which a script passes to `output --since`.
- **`output`** is `read` with `mode = "output"`. It returns what the replay buffer holds since an offset immediately, so a script polls instead of blocking.
- No new dependency.

### D11. Crates, features and special builds

- `querymt-agent-runtime`:
  - new module `terminal/` (host, state model, limits), compiled for `cfg(unix)`;
  - ACP handlers in `agent/handle/ext_terminal.rs`;
  - mesh routes and relay in `agent/remote/terminal_relay.rs` under `cfg(feature = "remote")`;
  - config in `config/terminal.rs`.
- New dependencies are crate-local (not workspace) and target-gated to `cfg(unix)`: a PTY crate (`portable-pty` is the first candidate, MIT) and the emulator crate. Run `cargo hakari generate` / `manage-deps` afterwards.
- `querymt-remote`: `InboundAccess::Shell` only.
- `querymt-agent-protocol-types`: typeshare DTOs.
- `querymt-gpui`: the emulator crate on both native and wasm.
- `qmacp`: no new dependency.
- Not affected: provider crates and wasm32-wasip1 plugins. Python and mobile-ffi inherit the runtime behaviour, but no binding is added.

## Risks / Trade-offs

- **[ACP has no authentication, so terminals put a shell one step away from anyone who can reach the ACP endpoint]**:
  - Prompting the agent to run `shell` already gives the same access, but terminals are more direct.
  - Mitigation: `[terminal] enabled = false`, the existing same-origin guard on the dashboard WebSocket, and a docs warning. ACP authentication is the real fix and is tracked separately.
- **[Emulator crate does not build for wasm]**: the spike settles this first. Fallback: a different crate for Desktop that passes the same resync conformance test.
- **[Mesh chattiness]**: interactive typing produces many small messages. Mitigation: per-attachment batching (8 ms / 32 KiB) and input coalescing in clients (Desktop sends at most one input request in flight per terminal and coalesces keys typed meanwhile).
- **[Orphaned processes on a crash]**: with `setsid`, an abrupt `qmtcode` death can leave a shell running. The PTY master closing sends SIGHUP to the session's processes, which covers ordinary shells. Daemons the user started deliberately are the user's business, as with the `shell` tool.
- **[Latest-wins resize]** can reflow the screen for another viewer. That is accepted for v1 (Q2).

## Migration Plan

- This change is additive: there is no DB migration or config migration, and `[terminal]` defaults apply when the table is absent.
- Older peers have no terminal routes, so opening a terminal on a session they host reports `terminal_unsupported`.
- Older clients don't call the new methods.

## Open Questions

- **Q1 (with Viktor):** one terminal per session, or several? The wire supports several either way (D1). The default of `max_per_session` (proposed 4) decides the product behaviour.
- **Q2:** latest-wins resize, or smallest-attached?
- **Q3:** should `enabled` default to `true` while ACP has no authentication?
- **Q4:** should a remote terminal's host user and node be confirmed in the UI on first open per node, or is the node label in the panel enough? Currently no prompt is proposed, per the mesh-peer-access "no extra prompts" rule.
- **Q5:** should the 10-minute retention of exited terminals and the 256 KiB replay buffer be configurable?
