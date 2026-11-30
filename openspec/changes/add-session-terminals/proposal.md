# Proposal: Session terminals

## Why

A user working in a session often needs to do something small themselves: check `git status`, run a test, look at a log, restart a dev server. Today they either ask the agent (a model round trip, tokens and a transcript entry for a one-line command) or leave QueryMT Desktop for a separate terminal and work out by hand where the session's workspace is.

The second option often doesn't work. A QueryMT session doesn't necessarily run on the machine showing the UI:

- Desktop may be connected over WebSocket to a `qmtcode` on another machine.
- The session may be hosted by a mesh peer and attached through the local agent.
- The workspace may be a managed git worktree in a path the user never typed.

A plain terminal on the UI's machine opens in the wrong place, often on the wrong computer. Reaching the session's workspace means SSH, which needs its own accounts, keys, open ports and the exact path. QueryMT already has its own way to authenticate peers (mesh identity), decide who may run commands (the per-peer Shell grant) and carry streams between nodes.

The terminal people expect is the one in Zed or VS Code: a panel next to the work, opened in the project directory. In QueryMT, "next to the work" means **where the session runs**. A terminal belongs to a session. It starts in the session's workspace on the node that hosts the session, and its bytes travel over the connections QueryMT already has. In effect, it is SSH without SSH, scoped to a session and authorized by the existing grants.

## What Changes

- **Session terminals on the host.** The node that hosts a session can run interactive pseudo-terminal (PTY) shells for that session:
  - each shell starts in the session's workspace (its worktree for worktree sessions) with the host user's shell;
  - each terminal has an ID and belongs to its session;
  - terminals keep running while no client is attached, until the shell exits, someone closes the terminal, the session is deleted, the detached timeout expires or `qmtcode` stops;
  - the host keeps the terminal's screen state, so any client that attaches or reattaches gets the current screen and then live output.
- **Remote sessions get remote terminals.** For a session hosted by a mesh peer:
  - the attaching agent forwards terminal requests and the output stream over the mesh to the session's host;
  - the host authorizes them with the requesting node's existing mesh grant: **Full access**, or **Custom with Shell On**. No new grant, toggle or approval prompt is added. Revoking Shell closes that peer's terminals.
  - the agent's tool approval lists, hooks and tool deny rules keep governing the model only; they do not apply to the user's terminal.
- **ACP methods and notifications** (QueryMT extensions, advertised in `querymt/capabilities`):
  - methods to open, list, attach, detach, write input, resize, read the screen and close a session terminal;
  - notifications for ordered output, exit and terminal-list changes.
  - These are not ACP's client-side `terminal/*` capability, which stays unimplemented (`"terminal": false`).
- **Host configuration:** new `[terminal]` section in the agent TOML (single and quorum): `enabled`, `shell`, `max_per_session`, `max_total`, `scrollback_lines`, `detached_timeout_secs`.
- **QueryMT Desktop** (`querymt-gpui`), on desktop and web:
  - a terminal panel on the session page, toggled with Ctrl+\`, with one tab per terminal of the shown session;
  - the panel names the node a terminal runs on;
  - basic emulation: colours, the alternate screen, scrollback, selection and copy, paste (bracketed when the program asks), keyboard input including Ctrl keys, and resizing.
- **qmacp:** a non-blocking `qmacp terminal` command group to open, list, send input, read the screen, read buffered output since an offset, and close. Each command makes one request and exits.
- **ACP for one-shot clients:** input and resize do not require an attachment, and `read` gains an `output` mode that returns buffered output since an offset without waiting.

## Non-goals

- ACP's client-side terminal capability (`terminal/create` and related methods, where the agent asks the client to run commands). Desktop keeps advertising `"terminal": false`.
- Letting the model see or drive a session terminal. No terminal I/O enters the transcript, model context or session history, and no tool is added. A later change may add "send selection to composer".
- Terminals that survive a `qmtcode` restart, and persisting terminal output to the session DB.
- Terminals not attached to a session ("host shell"), and terminals on the UI's own machine for a session hosted elsewhere.
- A sandbox or restricted shell. The Shell grant stays "allows the unsandboxed shell".
- Windows hosts. Linux and macOS hosts only; Windows reports terminals as unsupported. Windows Desktop clients can still use terminals on Linux/macOS hosts.
- Mouse reporting to terminal programs, hyperlink detection, find in terminal, split panes, the quick panel, and terminal tabs outside the session page.
- ACP authentication (planned separately). A client that reaches the ACP endpoint already acts with the host owner's authority.
- An interactive `qmacp terminal attach`. qmacp stays a non-blocking CLI; interactive use is Desktop's and the web build's job.

## Capabilities

### New Capabilities

- `session-terminals`:
  - host-side terminal lifecycle, workspace and environment, limits and configuration;
  - authority for local clients and mesh peers, including revocation;
  - attach, screen resync and ordered output across the mesh.
- `session-terminals-acp`: the ACP extension methods, notifications, capability advertisement and payload shapes.
- `desktop-session-terminal`: the terminal panel in QueryMT Desktop (desktop and web builds).
- `qmacp-session-terminals`: the `qmacp terminal` commands.

### Modified Capabilities

None. Mesh authorization reuses the Shell control specified by the in-flight `add-mesh-peer-access` change (`mesh-peer-access` / "Custom grants have an explicit Shell control"). That capability is not yet in `openspec/specs/`, so this change states its own terminal rule against it instead of modifying it. If `add-mesh-peer-access` archives first, the Shell requirement's wording ("allows the unsandboxed shell") already covers terminals; no edit is required.

## Impact

- **`querymt-agent-runtime`** (`remote`, `api`):
  - new terminal host service (PTY, screen model, limits);
  - new ACP extension methods and notifications, plus the `querymt/capabilities` fields `session_terminals_version` and its methods/notifications lists;
  - new mesh routes on the session host and a per-attachment terminal relay on the attaching agent, gated by `remote`;
  - new agent TOML section `[terminal]`, with JsonSchema and docs.
  - **BREAKING** (behaviour): a peer holding Full or Custom+Shell can now open interactive shells on the host. The grant already allowed the unsandboxed shell, but this is a new, direct way to use it.
- **`querymt-agent`** (`dashboard-server`, `remote`): WebSocket and stdio ACP wiring for per-connection terminal attachments, and the dashboard same-origin router serves the new methods unchanged.
- **`querymt-remote`** (`kameo-mesh`): no grant shape change. Public Rust API: a new `InboundAccess::Shell` variant, which permits a route when the caller's grant allows Shell. The mesh routes for terminals are new; older peers lack them and report `terminal_unsupported`.
- **`querymt-agent-protocol-types`**: new typeshare DTOs for the terminal payloads (consumed by querymt-gpui).
- **`querymt-gpui`**: terminal panel, emulator and renderer, key routing.
  - New dependency: a terminal emulator crate; the choice is decided by the task 1 spike, and the web build must compile it for `wasm32-unknown-unknown`.
  - Desktop's grant editor text for Shell mentions terminals.
- **`qmacp`**: new non-blocking `terminal` subcommands; no new dependency.
- **New dependencies** in `querymt-agent-runtime`, crate-local and only on the native unix target:
  - a PTY crate;
  - a terminal state model (the same emulator crate as Desktop where possible).

  None reach provider crates or wasm32-wasip1 plugins.
- **No change to:** the session DB schema, the Extism plugin contract, provider wire shapes, hooks or middleware.
- **CHANGELOG.md:** an Unreleased entry for the new ACP methods, the `[terminal]` config and the BREAKING note above.
