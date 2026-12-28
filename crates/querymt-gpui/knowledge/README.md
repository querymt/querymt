---
id: gpui-repository-map
title: querymt-gpui repository map
description: What the app is, how its layers stack (transport, RPC, store, open sessions, UI, quick panel, self-update) and which note explains each, plus which OpenSpec change a "design Dn" citation means.
tags: architecture, map, overview, layers, modules, design decisions, openspec, citations
knowledge_paths: ["crates/querymt-gpui/src/main.rs", "crates/querymt-gpui/src/ui/mod.rs"]
knowledge_sources: ["crates/querymt-gpui/src/main.rs"]
---

# querymt-gpui repository map

A GPUI desktop client for QueryMT agents (`qmtcode`), speaking ACP (JSON-RPC 2.0) to them.
One binary crate, no library target, two build targets from the same UI code: a native
window (macOS, Windows, X11, Wayland) and a wasm32 web app rendered into a `<canvas>`
(`src/main.rs`: `main` for native, `web::start` for wasm, both call `run`). The native
entry point parses launch options with Clap before starting the GUI.

## Layers

Roughly bottom-up, but not a strict stack. The store owns the connections and creates,
routes inputs to and rebinds the open sessions; an open session never touches the store
entity: it talks to its agent through the RPC client it was handed and reports back with
events (see [sessions.md](sessions.md), "Calls go one way"). The UI and the quick panel
read the store and hold open sessions.

1. **Transport** (`src/transport.rs`): byte pipes to an agent. WebSocket on a native
   background thread (rustls), a local `qmtcode --acp` process over stdio, or the
   browser `WebSocket` on the web. See [agent-connection.md](agent-connection.md).
2. **RPC** (`src/rpc.rs`): minimal JSON-RPC 2.0 client; `src/rpc_log.rs` records traffic
   for the debug events viewer while Developer mode is on, with MCP server secrets redacted.
3. **Store** (`src/store.rs`, `src/store/*.rs`): `AgentsStore`, the one GPUI entity that
   owns agent configs, preferences, connections (`AgentRuntime` per agent), the session
   catalog, pending permission/elicitation requests, saved MCP servers and the weak index of
   open sessions. `store.rs` keeps the struct and the module wiring; the clusters live in
   `store/{requests,runtime,prefs,persist,connection,models,catalog,references,hub,invites,auth,wire}.rs`
   and `store/types/*.rs` (design D5 of `restructure-gpui-large-modules`; the table in
   [agent-connection.md](agent-connection.md) lists them). The state is in plain sub-states
   (`Requests`, `Prefs`, `DelegateReferences`, `OpenSessions`, and the groups of
   `AgentRuntime`: `Connection`, `Catalog`, `ModelsState`, `MeshState`, `AuthState`), and
   `AgentsStore.prefs`, `configs`, `launch` and `requests` are read through `prefs()`,
   `configs()`, `launch_state()` and `requests()`; see "Sub-states and accessors" in
   [agent-connection.md](agent-connection.md), and
   [mcp-servers.md](mcp-servers.md) for MCP servers (saved servers, secrets in the OS
   credential store, attaching them to sessions, the tool inventory).
4. **Open sessions** (`src/session.rs`, `src/session/*.rs`): one `OpenSession` entity per
   open conversation, wrapping a `SessionView` read model projected from
   `querymt_agent_session_core::SessionCore`. See [sessions.md](sessions.md).
5. **UI** (`src/ui/*.rs`): `QmtApp` root view with pages, and `SessionPane`, the one
   session surface reused by the main window and the quick panel. `QmtApp` keeps the shell
   and holds each page's state in a plain sub-state (`SessionsUi`, `SettingsUi`, `AgentsUi`,
   `MeshUi`, `PaletteUi`, `StartUi`) that never takes `Context`; the table of groups, modules
   and owned state is in [ui.md](ui.md), "QmtApp sub-states".
6. **Quick panel** (`src/quick/`, native only): floating HUD chat summoned by a global
   shortcut, tray icon, single-instance socket, and `qmt://` invite links delivered to the
   running app (the Join dialog; see [agent-connection.md](agent-connection.md) for the flow).
   See [quick-panel.md](quick-panel.md).

Beside the stack: **theme and typography** (`src/theme/`, see [ui.md](ui.md)), and
**self-update** (`src/update/`, `src/store/updates.rs`, `src/ui/updates.rs`, native only;
see [updates.md](updates.md)). Build, test and CI conventions, and the offscreen film
harness (`src/film/`, test-only), are in [development.md](development.md).

## Top-level files

| File | Purpose |
|------|---------|
| `../src/main.rs` | Native and wasm entry points, the native Clap launch options (`CliArgs`: `--quick`, `--agent`, `--page`, `--version`; kept as a GPUI global for the store and navigation), font, icon and brand-glyph assets (`brand/querymt{,-dark,-small}.svg`, and the MCP mark `assets/icons/mcp.svg` at `MCP_ICON_PATH`), shared `run` (which kills every local agent on app quit) and the native startup `open_at_startup` (awaits the asynchronous main window, then activates the app and installs the quick host; a refused window exits 1 with `startup_failure`); release Windows builds use the GUI subsystem (no console window). |
| `../src/transport.rs` | WebSocket, stdio-process and browser transports, one `Connection` shape (with the local process's `Exit`); in test builds a thread-local `fake` connector that `connect` asks first. |
| `../src/agent_lifetime.rs` | Keeps local agent processes from outliving the app: Windows job object, Linux parent-death signal, process groups and `kill_all` on Unix (native only; see [updates.md](updates.md)). |
| `../src/rpc.rs` | JSON-RPC 2.0 client: request lifetime, response routing, inbound requests/notifications, and excluding turn excerpts from wire logs. |
| `../src/rpc_log.rs` | Per-agent JSON-RPC recorder for the debug events viewer (Developer mode); redacts `mcpServers` secrets. |
| `../src/store.rs` | The `AgentsStore` struct (configs, prefs, saved MCP servers, connections, catalog, requests, open-session hub, the pending quotes of each session), `StoreEvent`, the small config accessors, and the `mod` and `pub use` lines of the store modules below; the clusters (requests, runtime, prefs with each mode's picked model `mode_picks` and the diff layout `Prefs.diff_layout`, persistence, connection, models and picks, catalog, delegate references, the open-session hub with the `SessionCaps` it hands an open session such as `remote_attach`, invites, auth, wire helpers) are in `store/*.rs`, listed in [agent-connection.md](agent-connection.md); `store/request_help.rs` turns an elicitation into the text its card's Copy copies (`request_text`). `store.rs` re-exports only the names with more than three reader files outside `src/store*` (`SessionSummary`, `ConnState`, `Model`, `AgentConfig`, `Endpoint`, `Prefs`, `DiffLayout`, `Attachment`, `AgentRuntime`, `MeshStatus`, `ProviderAuth`, `RemoteOwner`); the rest are read through their module (`crate::store::prefs::LAUNCH_MODES`, `store::requests::PendingRequest`, `store::types::mesh::MeshNode`), design D8 of `finish-gpui-restructure`. |
| `../src/session.rs` | The `SessionView` struct, transcript display types (`Item`, `ItemKind` with its `Command` row and `CommandState`, `ToolCall` with its never-reused `uid`, its derived result and argument views and its `command()`, …), a load's remote attachment (`RemoteLink`, `Detached`; see [sessions.md](sessions.md)), the session module root, and `session/patch.rs` (the patch text the diff viewer shows; see [ui.md](ui.md)), `session/result_view.rs`, `session/ansi.rs` and `session/worktree_reply.rs` (what the tool and `/worktree` reply cards show). |
| `../src/search.rs` | One fuzzy matcher (frizbee) behind every search box. |
| `../src/theme/mod.rs` | Theme module root: QueryMT design tokens applied to the kit theme, the `Palette` global, `apply`/`apply_with`. |
| `../src/local_agent.rs` | Which `qmtcode` a process agent runs: the bundled copy first, then PATH (native only). |
| `../src/update/mod.rs` | Self-update policy as pure functions: channel, version comparison, skip rule, and whether an install started before the last quit did not finish (native only). |
| `../src/film/mod.rs` | Test-only offscreen film harness for demo clips; can open a world on a page (a fixture world is ready to use: its model is the one chosen for new sessions, and its agent title names the agent) and answer a restarted bundled agent with scripted processes, including a turn after the restart; a scene names its targets by element id, by a gpui-kit driver selector (`label:Save`, `role:listboxoption label:docs`) or by point, and scripts the agent's other answers (`[[world.reply]]`), saved MCP servers, model entries and session history, including sessions that appear, finish and are archived while the clip runs, some on a mesh peer (`film/sessions.rs`; see [development.md](development.md)); the ignored `question_stepper_previews` renders the stepped question card's states, and `approval_card_previews` captures the inline approval card with multiline arguments in light and dark themes. `approval_card_previews` requires `QMT_PREVIEW_OUT`; `question_stepper_previews` uses it if set and has a default output directory otherwise. |
| `../src/highlight.rs` | Standalone syntect highlighting for tool output and Markdown fences. |
| `../src/usage.rs` | Token, cost and active-time model for the session usage popover. |
| `../src/telemetry.rs` | OpenTelemetry export: to `otel.query.mt` (scrubbed by `querymt-telemetry-scrub`) while usage data is on, to the user's own collector when `OTEL_EXPORTER_OTLP_ENDPOINT` is set (each signal still scrubbed when it resolves to `otel.query.mt`), nowhere with `QMT_NO_TELEMETRY` (native only). |
| `../src/usage_data.rs` | The Usage data choice: pure rules (upgrade default, effective value, environment override). See [updates.md](updates.md). |
| `../src/profile_templates.rs` | Curated agent profiles copied into `~/.qmt/profiles` on request. |
| `../src/util.rs` | Clock, timestamps, labels, session titles as one line (`title_line`), the front matter of a message (`split_front_matter`) and the agent-message header of a reply (`reply_body`). |
| `../build.rs` | Downloads, verifies and caches the pinned IBM Plex fonts for embedding; sets the build version (`QMT_BUILD_VERSION`, plus `QMT_CLI_VERSION` with the source revision via `querymt-utils/build_support/version.rs`) and the update channel; for Windows targets it embeds the exe icon and version information (`packaging/icons/icon.ico`; required when `CI` is set, otherwise a missing resource compiler only warns). |

## Where decisions are written down

Module docs cite design decisions as "design Dn". The number refers to one OpenSpec
change's `design.md`, not a global list, and every change numbers from D1, so the same
number means different things in different changes. Some files cite more than one change.
Which change a citation means, by topic:

- **`use-agent-session-core`** (`openspec/changes/use-agent-session-core/design.md`):
  projection D1/D2, overlay D3, input mapping D4, batching and background hydration D6,
  turn helpers D7, differential (golden) tests D8, context indicator D10. Cited from
  `src/session/projection.rs`, `overlay.rs`, `view.rs` (except D9), `golden.rs`,
  `view_tests.rs`, and from `src/session/open.rs` for **D6** (flush and hydration).
- **`add-quick-session-panel`** (`openspec/changes/add-quick-session-panel/design.md`):
  open-session entity D1, one-way calls D2, `SessionKey` newtypes D3, one prompt path D4,
  launch D5, `SessionPane` densities D6, quick panel D7–D18. Cited from
  `src/session/open.rs` (D2–D4), `src/store.rs` (D1), `src/store/prefs.rs` (D18), `src/store/launch.rs`,
  `src/ui/session_pane.rs`, `src/ui/session_view.rs` and `src/ui/session_view/` (D6, D15), `src/ui/model_picker.rs`,
  `src/ui/mod.rs`, `src/theme/mod.rs`, `src/ui/workspace_select.rs`, `src/ui/slash.rs`
  (D17) and everything in `src/quick/`.
- **`add-worktree-gc-card`** (archived,
  `openspec/changes/archive/2026-12-23-add-worktree-gc-card/design.md`; accepted spec
  `openspec/specs/desktop-worktree-replies/spec.md`): the
  `/worktree gc` report decoded into sections D1/D2, the full workspace id D3, collapsible
  sections and their row limit D4, quiet colours D5, the card module D6. Cited from
  `src/session/worktree_reply.rs` (D1 to D3, D5) and
  `src/ui/session_view/tool_cards/worktree_gc.rs` (D4 to D6).
- **Desktop themes** (archived, `openspec/changes/archive/2026-11-27-desktop-themes/design.md`;
  accepted spec `openspec/specs/desktop-themes/spec.md`): vendored kit themes and the
  catalogue D1, kit theme to `Palette` D4, kit theme to `HighlightTheme` D5, accent presets
  D6, `apply` takes an `Appearance` D7, the themes converted from Zed
  (`assets/themes/extra/`) D11, the theme list in the palette D12. Cited from
  `src/theme/catalogue.rs`, `src/theme/accent.rs`, `src/theme/mod.rs` (D4, D7; its D17
  is the quick panel's) and `src/ui/keys/palette.rs` (D12).
- **`gpui-palette-quick-open`** (archived,
  `openspec/changes/archive/2026-12-01-gpui-palette-quick-open/design.md`; accepted spec
  `openspec/specs/command-palette/spec.md`): scope from the search text D1, two shortcuts
  and one handler D2, rows built once per frame D3, session rows D4, session order D5, the
  highlight on the previous session D6, placeholder, hint and empty lines D7. Cited from
  `src/ui/keys.rs` and `src/ui/keys/palette.rs`, beside D4, D5 and D6 of the slash-command changes and D12 of desktop
  themes: a D2, D3, D5, D6 or D7 about scopes, sessions or the footer is this change's;
  one about palette entries, subcommands or Tab is the slash commands'.
- **`gpui-mode-models`** (`openspec/changes/gpui-mode-models/design.md`): models per agent
  mode, the picker's "Recent" group, a session's model following its mode, serialized
  model changes, Shift+click in the quick panel. The code cites it by name ("mode-models",
  `gpui-mode-models`), not by Dn: `src/store/models.rs`, `src/ui/model_picker.rs`,
  `src/ui/start.rs`, `src/quick/mod.rs`, `src/quick/panel.rs`, and the tests in
  `src/ui/mode_follow_tests.rs`, `src/quick/tests.rs` and `src/store/open_tests.rs`.
- **`bundle-qmtcode-and-self-update`**
  (`openspec/changes/bundle-qmtcode-and-self-update/design.md`): bare `qmtcode`
  resolution D4, build channel D6, signed manifest D7, update state machine D8, install
  kinds D9, macOS/AppImage install D10, Windows install D11, UI D12. Cited from
  `src/update/install/*.rs`; see [updates.md](updates.md).
- **Slash commands and picker search** (archived,
  `openspec/changes/archive/2026-11-24-add-slash-commands-and-picker-search/design.md`):
  early commands D3, commands from the projection D4, palette entries D5, composer command
  list D6, model picker cursor D7, frizbee matcher D8, background load on the view's own
  core D9. Cited from `src/store/early_commands.rs`, `src/store.rs` and
  `src/store/open_tests.rs` (D3), `src/ui/slash.rs` (D4, D6), `src/ui/keys.rs` (D5) and
  `src/session/view.rs` (**D9**).
- **`attach-session-mcp-servers`** (`openspec/changes/attach-session-mcp-servers/design.md`):
  secrets in the OS credential store D9, the attach flow, snapshots and the follow-up after
  load D10, connectors in the saved servers' list D13, attached servers not hidden by the
  agent's tool allow-list D14 (the desktop side: the "tools left out" chip). Cited from
  `src/store/mcp_servers.rs`, `mcp_secrets.rs` and `mcp_session.rs`, `src/ui/mcp_*.rs`,
  `src/ui/session_tools.rs`, `src/ui/connectors.rs`, `src/store/hub.rs` (D10),
  `src/store/open_tests.rs` (D13) and `src/ui/session_view/` (D13, beside its own D15 of
  the quick-panel change); `src/store/mcp_tools.rs` cites task 6.2 only. See
  [mcp-servers.md](mcp-servers.md).
- **`restructure-gpui-large-modules`**
  (`openspec/changes/archive/2026-12-13-restructure-gpui-large-modules/design.md`): the split of the large
  files, with the layout of `src/store/` in D5, the field visibility rule in D6
  (`pub(super)` for what a sibling module needs), the sub-states in D7, the `AgentRuntime`
  groups in D8, the private `AgentsStore` fields in D9, the layout of the UI splits (`model_picker/`,
  `keys/`, `mesh_sharing/`) in D10 and the source budget in D12. Cited from
  `src/source_budget_tests.rs` (D12) and the "Restructuring large modules" section of
  [development.md](development.md); the module docs of the moved code keep their old
  citations.

Other changes with their own D1…: in flight (`openspec/changes/`) `add-session-find`
(cited from `src/ui/find.rs`), `add-slash-command-replies`, `quick-panel-status-and-keys`
and `quick-picker-progress`; archived
(`openspec/changes/archive/<date>-<name>/`) `slash-command-actions`,
`slash-command-transcript` and `add-palette-subcommands`. When a citation does not fit
the decision you find, check the change whose topic matches; a change that is not in
`openspec/changes/` has been archived under a dated name. New citations
should name the change when it is not the file's usual one ("design D6 of
`use-agent-session-core`").

Accepted behaviour lives in `openspec/specs/*/spec.md`; in-flight changes in
`openspec/changes/*/` (proposal, design, tasks, delta specs).

## Desktop parity

Many modules mirror the Svelte desktop app (`querymt-desktop`) and name the desktop
component or store they port in their module doc (for example `src/store/fork.rs` ports
`forkActiveSessionAt`). When behaviour is unclear, the desktop original is the reference.
