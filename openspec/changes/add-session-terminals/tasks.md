# Tasks

## Verification commands

Run these in the Nix devShell:

- `querymt-remote`: `cargo nextest run -p querymt-remote --all-features -E 'test(/<name>/)'`
- `querymt-agent-runtime`: `cargo nextest run -p querymt-agent-runtime --features remote,oauth,plugin-loaders,api -E 'test(/<name>/)'` (alias `cargo t-runtime`)
- `querymt-agent`: `cargo nextest run -p querymt-agent --features dashboard-server,oauth,zbus-secret-service,systemd-credentials,remote -E 'test(/<name>/)'` (alias `cargo t-agent`)
- `querymt-agent-protocol-types`: `cargo nextest run -p querymt-agent-protocol-types --features test-support -E 'test(/<name>/)'`
- `querymt-gpui`: `cargo nextest run -p querymt-gpui --bins -E 'test(/<name>/)'` (alias `cargo t-gpui`)
- `qmacp`: `cargo nextest run -p qmacp -E 'test(/<name>/)'`
- Web build: `RUSTC_BOOTSTRAP=1 cargo build --locked --bin querymt-gpui --target wasm32-unknown-unknown`

Per package, run `cargo check`, then the focused nextest filter, then `cargo fmt -p <package> -- --check`, then clippy with that package's CI features and `-D warnings`.

Scenario references below have the form `<capability> / <Scenario name>`. Each test is named after its scenario in snake_case.

## 1. Spike: emulator and PTY crates (no behaviour)

- [ ] 1.1 Evaluate `alacritty_terminal` (Apache-2.0) as the shared emulator (design D9). Check:
  - (a) xterm coverage: the alternate screen, bracketed paste, application cursor and keypad modes, 256 and true colour, and OSC 0/2 titles;
  - (b) grid and scrollback access, enough to generate a resync;
  - (c) `cargo build --target wasm32-unknown-unknown` of a minimal crate using it with PTY/event-loop parts disabled.

  Record the result and the chosen crate(s) in `design.md` D9. If (c) fails, choose and record a Desktop-side crate that passes (a) and (b).
- [ ] 1.2 Choose the PTY crate (`portable-pty`, MIT, first candidate). Confirm on Linux and macOS: spawn with `setsid` plus a controlling TTY, resize delivers `SIGWINCH`, process-group kill, and reaping without a blocking thread per terminal. Record the result in D11.
- [ ] 1.3 Add the dependencies as crate-local and `cfg(unix)`-gated in `querymt-agent-runtime` and add the emulator to `querymt-gpui`. Run `cargo hakari generate && cargo hakari manage-deps`. Verify: `cargo hakari verify`, plus `cargo check` of each package and of the web build.

## 2. Host terminal core (`querymt-agent-runtime`, `terminal/`)

- [ ] 2.1 Implement the terminal state model wrapper:
  - feed bytes and track the offset;
  - keep the 256 KiB replay buffer;
  - generate a resync (D2).
- [ ] 2.2 Implement `TerminalHost`: open (resolve the session `cwd` and spawn per D7), list, attach and detach with per-attachment windows (D3), input with `seq` deduplication per input stream, no attachment required (D3), resize (latest wins), read (screen or scrollback text, or buffered output since an offset, never waiting), and close (SIGHUP, then SIGKILL after 2 s, then reap). The read loop never waits on attachments.
- [ ] 2.3 Tests through `TerminalHost` with a real PTY (`cfg(unix)`). Each covers the named scenario:
  - `session-terminals / Terminal for a local session starts in its workspace`: `terminal_for_a_local_session_starts_in_its_workspace`
  - `session-terminals / Terminal for a worktree session starts in the worktree`: `terminal_for_a_worktree_session_starts_in_the_worktree`
  - `session-terminals / Session without a working directory has no terminal`: `session_without_a_working_directory_has_no_terminal`
  - `session-terminals / Terminal exports its session identity`: `terminal_exports_its_session_identity`
  - `session-terminals / Configured shell is used`: `configured_shell_is_used`
  - `session-terminals / Shell cannot start`: `shell_cannot_start`
  - `session-terminals / Client disconnect keeps the shell running`: `client_disconnect_keeps_the_shell_running`
  - `session-terminals / Two clients share one terminal`: `two_clients_share_one_terminal`
  - `session-terminals / Reattach within the replay buffer gets only missing output`: `reattach_within_the_replay_buffer_gets_only_missing_output`
  - `session-terminals / Reattach after the replay buffer moved on gets a resync`: `reattach_after_the_replay_buffer_moved_on_gets_a_resync`
  - `session-terminals / Slow client does not stall the shell`: `slow_client_does_not_stall_the_shell`
  - `session-terminals / Retried input is not typed twice`: `retried_input_is_not_typed_twice`
  - `session-terminals / Oversized input is refused`: `oversized_input_is_refused`
  - `session-terminals / Resize reaches the running program`: `resize_reaches_the_running_program`
  - `session-terminals / Invalid size is refused`: `invalid_size_is_refused`
  - `session-terminals / Close terminates the process group`: `close_terminates_the_process_group`
  - `session-terminals / Shell exit keeps the final screen`: `shell_exit_keeps_the_final_screen`
  - `session-terminals / Detached terminal times out`: `detached_terminal_times_out` (paused tokio clock)
  - `session-terminals / Per-session limit is enforced`: `per_session_limit_is_enforced`
  - `session-terminals / Host-wide limit is enforced`: `host_wide_limit_is_enforced`
- [ ] 2.4 Resync conformance test: `reattach_shows_the_current_screen_of_a_full_screen_program`, covering `session-terminals / Reattach shows the current screen of a full-screen program`.
  - Replay a recorded `top`/`vim` byte fixture (stored under `tests/fixtures/terminal/`) past the replay buffer.
  - Generate the resync, apply it to a fresh emulator, and assert the grids are equal cell for cell, including the alternate screen and cursor.
  - If task 1.1 chose a different Desktop crate, the same fixture test also runs in `querymt-gpui` (task 6.2).
- [ ] 2.5 Session lifecycle hooks: close on session delete, keep terminals on unload, close everything on shutdown (`acp/shutdown.rs`). Tests:
  - `session-terminals / Deleting the session closes its terminals`: `deleting_the_session_closes_its_terminals`
  - `session-terminals / Unloading the session keeps its terminals`: `unloading_the_session_keeps_its_terminals`
  - `session-terminals / Shutdown closes every terminal`: `shutdown_closes_every_terminal`
- [ ] 2.6 Tool policy isolation. Tests:
  - `session-terminals / Denied shell tool does not block the terminal`: `denied_shell_tool_does_not_block_the_terminal`, with `tool_config.deny = ["shell"]`.
  - `session-terminals / Terminal activity is not in the session`: `terminal_activity_is_not_in_the_session`. It runs a command in a terminal, reloads the session, asserts no event or history entry contains the command or its output, and asserts the next mock-provider request contains neither.
- [ ] 2.7 Unsupported host path: `TerminalHost::unsupported()` is the constructor used under `cfg(not(unix))`. Test `windows_host` (`session-terminals / Windows host`) exercises it on every platform and asserts `terminal_unsupported` and no capability advertisement. Real Windows behaviour is checked by hand on a Windows host before archiving, because CI has no Windows agent job. Record the result here.
- [ ] 2.8 Run the full `querymt-agent-runtime` suite with CI features, then fmt and `cargo cl-runtime`. Record the counts here.

## 3. Configuration (`querymt-agent-runtime`, `config/terminal.rs`)

- [ ] 3.1 Add the `[terminal]` table to `SingleAgentConfig` and the quorum config with `deny_unknown_fields`, defaults, range checks, the `max_total ≥ max_per_session` check and a JsonSchema entry. Wire it into `TerminalHost`, including `enabled = false`. Tests in `config/tests.rs`:
  - `session-terminals / Defaults apply without a terminal table`: `defaults_apply_without_a_terminal_table`
  - `session-terminals / Enable and shell settings are accepted`: `enable_and_shell_settings_are_accepted`
  - `session-terminals / Limit settings are accepted`: `limit_settings_are_accepted`
  - `session-terminals / Invalid terminal settings are rejected`: `invalid_terminal_settings_are_rejected`
  - `session-terminals / Terminals disabled on the host`: `terminals_disabled_on_the_host`
- [ ] 3.2 Document `[terminal]` in `docs/docs/agent/configuration.md`: every key, type, default and limit, the security note about unauthenticated ACP endpoints, and that the Shell grant covers terminals. Verify: the docs build is clean.

## 4. ACP surface (`querymt-agent-runtime`, `agent/handle/ext_terminal.rs`; `querymt-agent-protocol-types`)

- [ ] 4.1 Add typeshare DTOs for every terminal request, result, summary, exit and notification, with camelCase JSON. Regenerate the typeshare output. Verify: `cargo nextest run -p querymt-agent-protocol-types --features test-support -E 'test(/terminal/)'` with serde round-trip tests of the documented shapes.
- [ ] 4.2 Register the eight methods in `ext_method_handler`, accepting the leading `_`. Advertise `session_terminals_version`, the methods and the notifications in `handle_ext_capabilities`, but only when terminals are enabled and supported. Tests:
  - `session-terminals-acp / Capabilities list the terminal methods`: `capabilities_list_the_terminal_methods`
  - `session-terminals-acp / Disabled host advertises no terminal support`: `disabled_host_advertises_no_terminal_support`
- [ ] 4.3 Track attachments per connection (per-connection registry on the client bridge), send output and exit notifications only to attached connections, send `changed` to connections that have the session open, and detach on connection close. Tests through the ACP stdio test harness:
  - `session-terminals-acp / Open returns an attached terminal`: `open_returns_an_attached_terminal`
  - `session-terminals-acp / Attach without an offset returns a resync`: `attach_without_an_offset_returns_a_resync`
  - `session-terminals-acp / Detach stops output only for that connection`: `detach_stops_output_only_for_that_connection`
  - `session-terminals-acp / Unattached connection receives no terminal output`: `unattached_connection_receives_no_terminal_output`
  - `session-terminals-acp / Output offsets are contiguous`: `output_offsets_are_contiguous`
  - `session-terminals-acp / Exit follows the last output`: `exit_follows_the_last_output`
  - `session-terminals-acp / Changed notification on open and exit`: `changed_notification_on_open_and_exit`
  - `session-terminals-acp / Input without attaching`: `input_without_attaching`
  - `session-terminals-acp / Close returns the exit`: `close_returns_the_exit`
  - `session-terminals-acp / Read the screen of a running program`: `read_the_screen_of_a_running_program`
  - `session-terminals-acp / Read output since an offset`: `read_output_since_an_offset` (also asserts the reply arrives while the shell stays idle)
  - `session-terminals-acp / Read output from an offset no longer buffered`: `read_output_from_an_offset_no_longer_buffered`
  - `session-terminals-acp / Unknown terminal`: `unknown_terminal`
- [ ] 4.4 WebSocket wiring in `querymt-agent` (`acp/websocket.rs`, including the dashboard same-origin router). Tests in `acp/websocket_tests.rs`:
  - `session-terminals-acp / Closing the ACP connection keeps the terminal`: `closing_the_acp_connection_keeps_the_terminal`
  - `session-terminals-acp / Client terminal capability stays off`: `client_terminal_capability_stays_off`. With `clientCapabilities.terminal = false`, it opens a session terminal and asserts the agent sent no `terminal/*` request.
  - `session-terminals / Host client manages a peer's terminal` is covered in task 5.4.

  Verify: `cargo t-agent -E 'test(/terminal/)'`.

## 5. Mesh routes and relay (`querymt-remote`, `querymt-agent-runtime` `cfg(feature = "remote")`)

- [ ] 5.1 Add `InboundAccess::Shell` and map it in `permits` to `allows_shell`. Test in `mesh_ingress/router/tests.rs`: `shell_route_requires_shell_grant` (Full allowed; Custom with Shell Off denied; Custom with Shell On allowed; Legacy denied). Setup coverage for task 5.3. Verify: `cargo nextest run -p querymt-remote --all-features -E 'test(/shell_route/)'`.
- [ ] 5.2 Add the wire messages and `register_terminal_routes` (design D5 table) on the session host. The `local` closures attach the authenticated `PeerRequest`. Add `TerminalRelayActor` on the attaching agent, registered owner-only like `register_session_relay`, with offset ordering, duplicate dropping, the 2 s / 64-batch gap rule and re-attach. Mint a `stream` UUID per (connection, terminal) for forwarded input; the host keys deduplication by (requester, stream) and expires idle streams after 10 minutes. Route ACP requests for remote sessions through `SessionActorRef::Remote`'s owner. Report an unknown-message reply as `terminal_unsupported`.
- [ ] 5.3 Tests on the two-node mesh fixture (`agent/remote/test_helpers.rs`):
  - `session-terminals / Terminal for a remote session runs on the session's host`: `terminal_for_a_remote_session_runs_on_the_sessions_host`
  - `session-terminals-acp / Open names the remote node`: `open_names_the_remote_node`
  - `session-terminals / Out-of-order mesh batches are delivered in order`: `out_of_order_mesh_batches_are_delivered_in_order` (relay unit test with permuted batches)
  - `session-terminals / Lost mesh batch is repaired by reattaching`: `lost_mesh_batch_is_repaired_by_reattaching` (drop one batch; assert re-attach and a contiguous or resynced stream)
  - `session-terminals / Custom peer with Shell On opens a terminal`: `custom_peer_with_shell_on_opens_a_terminal`
  - `session-terminals / Peer without Shell is refused`: `peer_without_shell_is_refused`
  - `session-terminals-acp / Remote denial uses the same code`: `remote_denial_uses_the_same_code`
  - `session-terminals / Peer cannot reach another peer's terminal`: `peer_cannot_reach_another_peers_terminal` (three nodes)
  - `session-terminals / Terminal ID under the wrong session is refused`: `terminal_id_under_the_wrong_session_is_refused`
  - `session-terminals / Session hosted by an older peer`: `session_hosted_by_an_older_peer` (host without terminal routes registered)
- [ ] 5.4 Revocation and host authority:
  - Subscribe `TerminalHost` to `GrantStore` policy changes and close the terminals of a peer that loses Shell, reusing the loss check pattern of `PeerSubscription::is_current`.
  - Tests:
    - `session-terminals / Revoking Shell closes the peer's terminals`: `revoking_shell_closes_the_peers_terminals`
    - `session-terminals / Revocation leaves other terminals running`: `revocation_leaves_other_terminals_running`
    - `session-terminals / Host client manages a peer's terminal`: `host_client_manages_a_peers_terminal`
- [ ] 5.5 Run the full `querymt-remote` (`--all-features`) and `querymt-agent-runtime` (CI features) suites, `cargo t-agent --no-run`, fmt and clippy. Record the counts here.

## 6. QueryMT Desktop (`querymt-gpui`)

- [ ] 6.1 Store and session wiring:
  - read `session_terminals_version` from the capabilities;
  - add per-`OpenSession` terminal state, with terminals listed on load and on `querymt/terminal/changed`;
  - route `output`/`exited`/`changed` in `AgentsStore::on_incoming`;
  - re-attach from the last offsets after `rebind_sessions`, respecting generations;
  - one input request in flight per terminal, with keys typed meanwhile coalesced.

  Tests in `src/store/open_tests.rs`:
  - `desktop-session-terminal / Agent without terminal support`: `agent_without_terminal_support`
  - `desktop-session-terminal / Terminal opened elsewhere appears`: `terminal_opened_elsewhere_appears`
  - `desktop-session-terminal / Agent reconnect reattaches terminals`: `agent_reconnect_reattaches_terminals`
  - `desktop-session-terminal / Access denied on a remote host`: `access_denied_on_a_remote_host`
- [ ] 6.2 `TerminalView` (emulator, cell painting with `kit::mono_px`, theme ANSI palette with a fallback, scrollback, selection, title) and xterm key encoding. `#[gpui_kit::test]` tests feeding byte fixtures:
  - `desktop-session-terminal / Full-screen program renders`: `full_screen_program_renders`
  - `desktop-session-terminal / Colours follow the theme`: `colours_follow_the_theme`
  - `desktop-session-terminal / Scroll back through earlier output`: `scroll_back_through_earlier_output`
  - `desktop-session-terminal / Copy a selection`: `copy_a_selection`
  - `desktop-session-terminal / Bracketed paste into a shell that requests it`: `bracketed_paste_into_a_shell_that_requests_it`
  - `desktop-session-terminal / Ctrl+C interrupts the running program`: `ctrl_c_interrupts_the_running_program` (asserts byte `0x03` is sent)
  - Plus the resync conformance fixture from task 2.4 if a different crate was chosen.
- [ ] 6.3 `TerminalPanel` on the session page: the Ctrl+\` action in `keys.rs`, the toolbar button and palette entry, tabs, the open button with its limit, the node label and remote marker, the exited line, error messages and debounced resize. Key routing while focused (D9): app Ctrl bindings, including `FindInSession`, yield to the terminal on Linux and Windows. Update the shortcut docs in `keys.rs`. GPUI tests:
  - `desktop-session-terminal / First toggle opens a terminal`: `first_toggle_opens_a_terminal`
  - `desktop-session-terminal / Hiding the panel keeps the terminal running`: `hiding_the_panel_keeps_the_terminal_running`
  - `desktop-session-terminal / Second terminal tab`: `second_terminal_tab`
  - `desktop-session-terminal / Switching sessions switches terminals`: `switching_sessions_switches_terminals`
  - `desktop-session-terminal / Limit reached disables opening`: `limit_reached_disables_opening`
  - `desktop-session-terminal / Remote session terminal names its node`: `remote_session_terminal_names_its_node`
  - `desktop-session-terminal / Ctrl+F reaches the shell on Linux`: `ctrl_f_reaches_the_shell_on_linux`
  - `desktop-session-terminal / Toggle shortcut works from the terminal`: `toggle_shortcut_works_from_the_terminal`
  - `desktop-session-terminal / Resizing the panel resizes the shell`: `resizing_the_panel_resizes_the_shell` (asserts one debounced `resize` after the drag)
  - `desktop-session-terminal / Exited terminal shows its status`: `exited_terminal_shows_its_status`
- [ ] 6.4 Change the Shell label in the mesh grant editor (`src/store/mesh_access.rs` UI) to mention terminals. Add `knowledge/terminal.md` (panel, view, key routing, reconnect) and link it from `knowledge/README.md`.
- [ ] 6.5 Web build: `desktop-session-terminal / Terminal in the web build`.
  - Automated: the wasm32 build command passes.
  - By hand: run `qmtcode --dashboard`, open the web UI, toggle a terminal, run `pwd` and `vim`. Record the result here.
- [ ] 6.6 By hand on macOS and Linux, Desktop against a local session and a mesh-hosted session: `htop`, `vim`, Ctrl+C, paste, resize, detach and reattach, and revoking Shell from the host. Record the results here.
- [ ] 6.7 Run `cargo t-gpui`, `cargo cl-gpui`, `cargo fmt -p querymt-gpui -- --check` and the wasm build. Record the counts here.

## 7. qmacp

- [ ] 7.1 Add the non-blocking `terminal` subcommands (`open`, `list`, `close`, `send`, `read`, `output`) in `src/terminal.rs` (D10), with capability checks and JSON errors. No `attach`, no raw mode, no waiting on output notifications. Tests in `crates/qmacp/tests/agent_workflows.rs`, against the existing mock ACP server extended with terminal methods:
  - `qmacp-session-terminals / Terminal commands on a server without support`: `terminal_commands_on_a_server_without_support`
  - `qmacp-session-terminals / No interactive attach`: `no_interactive_attach`
  - `qmacp-session-terminals / Open prints the terminal and leaves it running`: `open_prints_the_terminal_and_leaves_it_running`
  - `qmacp-session-terminals / Close prints the exit`: `close_prints_the_exit`
  - `qmacp-session-terminals / Send a command line`: `send_a_command_line`. It asserts that `send` sends `input` without `attach` and exits while the mock server is still producing output.
  - `qmacp-session-terminals / Send raw bytes from stdin`: `send_raw_bytes_from_stdin`
  - `qmacp-session-terminals / Read the screen as text`: `read_the_screen_as_text`
  - `qmacp-session-terminals / Poll output after a command`: `poll_output_after_a_command`
  - `qmacp-session-terminals / Nothing new to read`: `nothing_new_to_read`
  - `qmacp-session-terminals / Unknown terminal error`: `unknown_terminal_error`
- [ ] 7.2 By hand against a session hosted by a mesh peer ("ssh without ssh"): `open`, then `send ... --enter`, then `output --since` polling, then `close`. Record the result here.
- [ ] 7.3 Update the `qmacp` skill/README command list. Run the full `qmacp` suite, fmt and clippy. Record the counts here.

## 8. Downstream and change validation

- [ ] 8.1 Add a `CHANGELOG.md` Unreleased entry: the new ACP terminal methods and notifications, `[terminal]` config, `InboundAccess::Shell`, and **BREAKING** that Full or Custom+Shell peers can open interactive shells.
- [ ] 8.2 Downstream builds from `cargo tree -i querymt-agent-runtime --workspace --depth 1`: run `cargo t-agent --no-run`, then `cargo check` for `querymt-agent-py` and `querymt-mobile-ffi` with their usual features. No workspace-wide runs, and no `--all-features` on `querymt-agent`.
- [ ] 8.3 Run `openspec validate add-session-terminals --type change --strict --no-interactive`. Record the result here.
