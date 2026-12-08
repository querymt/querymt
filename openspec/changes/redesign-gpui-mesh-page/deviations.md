# Deviations

## DEV-1: `JoinFlow` state shape
- Ref: design.md D1; tasks 2.1
- Planned: states `Editing { text, preview }`, `ConfirmRestart`, `Restarting`, `Connecting { inviter_label }`, `Joined { outcome }`, `Failed { reason, message }`.
- Implemented: `JoinFlow { agent, text, preview, stage, pending_link, restarted }` with `JoinStage::{Editing, ConfirmRestart { sessions }, Restarting, Connecting, Joined(Joined), Failed(JoinFailure)}`. The text and the preview are fields of the flow, not of `Editing`, so a failed or restarting flow keeps the link without copying it between states; `JoinFailure` carries the reason (`InviterUnreachable`, `InviteInvalid`, `InviteExpired`, `MeshNotRunning`, `TimedOut`, `Other(message)`) and the message only for `Other`. The inviter label is computed from the preview (`JoinFlow::inviter_name`).
- Why: the field and preview must survive every stage (Try again, a link held across the restart); one struct avoids moving them on each transition. The behaviour of the D1 diagram is unchanged and tested.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted. Same behaviour as the D1 diagram, tested by the 2.1 tests; design.md D1 now describes the built shape.

## DEV-2: Names of joined meshes for `Leave mesh`
- Ref: design.md D8; spec desktop-mesh-page / Leave mesh
- Planned: the status line lists joined scopes from `querymt/mesh/status` `scopes: [{kind, id}]` and the confirmation names the mesh.
- Implemented: `scopes` carries no name in the agent contract, so the app names a joined mesh by (1) an optional `name`/`mesh_name` on the scope if the agent sends one, else (2) the mesh name remembered from a join in this app run (`AgentRuntime::mesh_names`, filled from the `mesh_id`/`mesh_name` of the `join` result), else (3) the shortened mesh id. The confirmation reads `Leave "<name>"` with that name.
- Why: the contract in the task gave `{ mesh_id }` only. After an app restart a mesh joined earlier shows its id until the agent adds a name to `scopes`.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted. The app tolerates scopes without a name (the agent contract has none: `MeshScopeInfo {kind, id}`) and still names the mesh in the confirmation; design.md D8 records the name sources.

## DEV-3: The instance socket listens whenever the app runs
- Ref: design.md D9; spec desktop-invite-links / A running app receives the link
- Planned: reuse the existing instance socket (`quick/instance.rs`), which listens only while the quick panel is enabled.
- Implemented: `QuickHost::install` always starts the listener (not in test builds), `sync` no longer drops it when the panel is disabled, and `restore_instance_socket` always re-listens. `main` forwards only `Command::Join` when the panel is disabled; a plain second launch without a link behaves as before.
- Why: a link must reach the running app whether or not the user enabled the quick panel.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted. Needed for the spec "A running app receives the link" with the panel off; a second plain launch only fails to bind and starts as before. design.md D9 updated; the stale doc comment of `restore_instance_socket` was corrected.

## DEV-4: Linux scheme registration lives in the `.desktop` file
- Ref: tasks 7.2, design.md D9
- Planned: `x-scheme-handler/qmt` in `scripts/package/linux.sh`.
- Implemented: `MimeType=x-scheme-handler/qmt;` is in `crates/querymt-gpui/packaging/linux/querymt-gpui.desktop` (which `linux.sh` copies into the AppImage and the deb; `Exec=` already had `%U`), and `linux.sh` fails the build when the file lacks that line. macOS (`CFBundleURLTypes`) and Windows (`HKCU\Software\Classes\qmt`) are as planned. Paths are under `crates/querymt-gpui/`.
- Why: the desktop entry is a separate file in the repository; a second copy in the script would drift.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted. The `.desktop` file (with `%U`) is what both AppImage and deb install; tasks.md 7.2 and design.md D9 updated.

## DEV-5: `Leave mesh` menu is on a row per joined mesh in the status card
- Ref: tasks 6.2; spec desktop-mesh-page / Leave mesh ("a menu in the status area")
- Planned: a status-line menu.
- Implemented: under the status line, one row per joined mesh ("Joined <name>") with an actions menu holding `Leave mesh`, drawn only when `querymt/mesh/leave` is advertised.
- Why: a mesh can be several; the menu needs one entry per mesh and the name next to it.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted. Matches the spec ("listed in the status area ... in a menu") and D8 ("a menu on each"); tasks.md 6.2 updated.

## DEV-6: Test names carry the module prefix of the focused filter
- Ref: tasks 5.1, 6.1, 6.4, 6.2
- Planned: tests named `creating_an_invite_shows_link_qr_and_copy`, `copying_the_link_says_copied`, `a_clipboard_link_is_offered_not_used`, `the_next_step_opens_the_inviter_dialog`, `enter_joins_like_the_button`, `the_web_build_joins_a_pasted_link`.
- Implemented: the same scenarios under `mesh_invite_creating_shows_link_qr_and_copy`, `mesh_invite_copying_the_link_says_copied`, `mesh_join_a_clipboard_link_is_offered_not_used`, `mesh_join_the_next_step_opens_the_inviter_dialog`, `mesh_join_enter_joins_like_the_button`, `mesh_join_the_web_build_joins_a_pasted_link`, plus `mesh_invite_failure_shows_in_place_and_keeps_the_choices` (dialog half of "Creation fails"). `leave_mesh_confirms_then_removes_its_peers` asserts the confirmation, the `querymt/mesh/leave` request with the mesh id; the removal of the peers is the re-read of the store test `leaving_sends_the_mesh_id_and_rereads`.
- Why: the filters of tasks 5.1 and 6.1 (`test(/mesh_invite/)`, `test(/mesh_join/)`) select by name; the store-level scenario keeps its planned name.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted. Names only; tasks.md 5.1, 6.1 and 6.4 now carry the built names.

## DEV-7: Scripted join errors have no `reason`
- Ref: design.md D11; tasks 8.1
- Planned: `join_error` in `[world.mesh.invite]` scripts a failing join.
- Implemented: the scripted error is a message only (the film harness `Reply` has no error data), so the app reads it by its words like an older agent (`join_error = "inviter unreachable"`). The `reason` path is covered by the store tests.
- Why: adding error data to the harness reply would change every scripted answer for no clip that needs it.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted. The `reason` mapping is covered by the store tests (`a_revoked_invite_offers_no_retry`, `an_unreachable_inviter_keeps_the_link`); design.md D11 notes it.

## DEV-8: The `mesh-invite` clip ends at "Copy link", without a peer joining
- Ref: tasks 8.2
- Planned: create, link and QR, a peer joins.
- Implemented: the existing scene (create, link and QR, copy) rendered as is; no step shows another machine joining.
- Why: the harness has no scripted notification for a peer arriving after an invite. The clip's story (invite, link, copy) is complete and `mesh-join` shows the receiving side.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted. No spec requirement or design decision covers clip content; `mesh-join` shows the receiving side. tasks.md 8.2 updated.

## DEV-9: The machine dialog of an agent without mesh access is mostly empty
- Ref: design.md D5, D6
- Planned: fixed-size dialog; for agents without mesh access v1 the sheet shows the include switch and the "can't choose what each peer may use" note.
- Implemented: as planned. The fixed 600 x 640 size leaves a large empty area for that case (seen in the `mesh-join` clip). Noted for review, not changed, because the fixed size is a requirement (the dialog "keeps its size").
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted. The fixed size is required by the spec ("keeps its size") and D6; design.md D5 notes the empty area for agents without mesh access v1.

## DEV-10: Join tests check the reason mapping, not a real two-node dial
- Ref: tasks 1.2; spec mesh-invite-acp / Inviter unreachable, Revoked invite, Already joined
- Planned: join failures exercised end to end.
- Implemented: `join_reports_inviter_unreachable` and `join_reports_revoked_invite` build the real `AdmissionError` / `InviteStore` revoke + `admit_peer` and check the `reason` mapping; `joining_twice_notifies_once` pre-seeds membership so neither call notifies (the first-join notification path is unchanged).
- Why: a real dial needs a network and takes up to 15 s.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted; a real dial needs network and up to 15 s; noted in task 1.2.

## DEV-11: Leave tests do not check peer lists
- Ref: tasks 1.3; spec mesh-invite-acp / Leave one of two meshes
- Planned: after leaving one mesh, the peers of the other remain listed.
- Implemented: `leaving_one_mesh_keeps_the_other` checks the status scopes and the saved state, plus a reload of the saved file into a fresh store standing in for a restart (a second runtime cannot boot in-process: "swarm already bootstrapped").
- Why: `querymt/mesh/nodes` only lists peers under active scopes (`remote_nodes.rs:123`).
- Contradicts a requirement or design decision: no
- Status: superseded
- Ruling: accepted; noted in task 1.3. Superseded by DEV-18: the gap it accepted hid a leave that kept peers listed. Tasks 10.1 and 10.2 cover the parts below the listing (routes and connections dropped, `is_left_mesh_peer` in the store); no test calls `list_remote_nodes` after a leave, so the listing path itself is still covered only by the manual check in 10.4.

## DEV-12: Hosted meshes cannot be left
- Ref: tasks 1.3; spec mesh-invite-acp / Leave
- Planned: `querymt/mesh/leave` removes the named mesh.
- Implemented: `leave` returns `left: false` where the role is Host or Both, and when the mesh is off.
- Why: the spec says leaving SHALL NOT remove meshes the agent hosts.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted; follows "SHALL NOT remove meshes the agent hosts"; noted in task 1.3.

## DEV-13: Mesh-off `already_joined` reads the default mesh state file
- Ref: tasks 1.1; spec mesh-invite-acp / Preview with mesh off, Already joined
- Planned: `inspectInvite` reports `already_joined` with mesh off.
- Implemented: reads the default `~/.qmt/mesh_state.json` (respects `QMT_CONFIG_DIR`) via the read-only `MeshStateStore::peek_active_mesh_ids`; an agent with a custom identity file would not see its own state file.
- Why: it is the same file the agent uses with no identity file (`mesh_bootstrap.rs:90`).
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted; noted in task 1.1.

## DEV-14: `inspectInvite` field names
- Ref: tasks 1.1; spec mesh-invite-acp
- Planned: the spec names no exact fields.
- Implemented: `mesh_name`, `inviter_peer_id`, `expires_at`, `expired`, `already_joined`.
- Why: the spec leaves the names open; these match the other mesh methods.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted.

## DEV-15: Pre-existing clippy failures fixed in this change
- Ref: task 9.1
- Planned: per-package checks pass with `-D warnings` for the changed packages and their dependents.
- Implemented: pre-existing clippy failures were fixed with minimal local changes and no behaviour change, by cfg-gating code to the features that use it (remote, oauth) rather than blanket allows. `querymt-remote`: `invite.rs` (`sample_grant`), `node_id.rs` (tests module), `provider_transport.rs` (`MESH_MESSAGE_SIZE_MAXIMUM`), and `required-features = ["kameo-mesh"]` for the `share_openai` example in `Cargo.toml`. `querymt-agent-runtime`: `session_registry.rs`, `delegation/root.rs`, `agent/protocol.rs` (`SkippedMcpKind` import, `start_mcp_server`), `agent/mcp.rs` (`with_secret_backend`), `agent/remote/tests.rs`, `agent/handle/core.rs`, `agent/handle/mcp_resume_tests.rs`, `agent/load_telemetry.rs`, `agent/session_actor.rs` (`is_local_node`), `session/load_snapshot.rs`, `session/provider.rs`, `dotagents/target_registry_tests.rs`, and the unused `agent` in `control/mesh.rs` `status` without `remote`.
- Why: 9.1 requires strict `-D warnings` passes.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted; user decision for 9.1: "Fix them in this change". Reviewed: the changes are cfg gates and one equivalent rewrite (`is_local_node`: `node == "local"`, or with `remote` the mesh peer id equals `node`, as before). With `remote` (every CI clippy and test feature set of test-agent.yml) and with `--all-features` (test-querymt-remote.yml) the compiled code is unchanged; without those features only dead or test-only code is removed.

## DEV-16: `querymt-mobile-ffi` is not checked with `-D warnings`; downstream Python crates are linted with `--no-deps`
- Ref: task 9.1
- Planned: per-package checks for every package downstream of `querymt-remote` and `querymt-agent-runtime`, strictly with `-D warnings`.
- Implemented: `querymt-mobile-ffi` fails `cargo clippy --all-targets -- -D warnings` with about 45 errors that exist without this change (17 missing `# Safety` docs in `lib.rs`; Android-only storage items in `storage.rs` that are dead on a host build; a few others). They were not fixed. The Python crates `querymt-py` and `querymt-agent-py` pass with `cargo clippy --no-deps` (with `PYO3_PYTHON=/opt/homebrew/bin/python3`, because the default interpreter is 3.9 and the crates need 3.10); without `--no-deps` the run stops on warnings in the unrelated provider crates `qmt-google` and `qmt-deepseek`, which are not downstream of this change.
- Why: CI states that the mobile crate is deliberately not built yet ("under heavy development"), and fixing it is a large change to an unrelated crate. The provider crates are dependencies of the Python crates, not part of the mesh change.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted. `querymt-mobile-ffi`: user decision (the crate is unstable and CI does not build it). Python crates: `--no-deps` lints exactly the packages 9.1 names (`cargo tree -i querymt-remote` / `-i querymt-agent-runtime` list `querymt-agent`, `querymt-agent-py`, `querymt-agent-runtime`, `querymt-mobile-ffi`, `querymt-py`, `querymt-remote`); `qmt-google` and `qmt-deepseek` are dependencies, not dependents, so their pre-existing warnings are outside 9.1 and outside decision (a), which covers the packages 9.1 checks. The Python 3.10+ interpreter is an environment requirement of PyO3, not a code change. tasks.md 9.1 records both exceptions.

## DEV-17: Hosted meshes were offered `Leave mesh`; status scopes now carry a `role`
- Ref: design.md D8; spec desktop-mesh-page / Leave mesh; spec mesh-invite-acp / Leave a joined mesh
- Planned: the status area lists the meshes the user joined, with `Leave mesh`; a hosted mesh has no Leave command (D8).
- Implemented (found in the whole-change review): creating an invite stores the hosted mesh as an Active entry (`upsert_hosted_mesh`), so `querymt/mesh/status` listed it as an `iroh` scope and the app showed "Joined <name>" with a `Leave mesh` that the agent answers with `left: false`. The store test stood in for a hosted mesh with `kind: "hosted"`, a shape the agent never sends. Fixed: `MeshScopeInfo` gains an optional `role` (`member`, `host`, `both`, read from the mesh state store; omitted when unknown), and `joined_meshes` keeps only `member` scopes (every `iroh` scope when an older agent sends no role). Tests: `leaving_one_mesh_keeps_the_other` asserts the roles; `leaving_sends_the_mesh_id_and_rereads` uses the real shapes (hosted, both, lan).
- Why: D8 and the spec only list joined meshes; the agent contract had no way to tell them apart.
- Contradicts a requirement or design decision: no (the change follows D8; the new field is additive)
- Status: resolved
- Ruling: resolved. Code now follows D8; design.md D8, proposal.md (wire shapes) and knowledge/agent-connection.md record the `role` field.

## DEV-18: Leaving a joined mesh kept its peers listed
- Ref: tasks 1.3, 10.1, 10.2; spec mesh-invite-acp / Leave a joined mesh, Leave one of two meshes; spec desktop-mesh-page / Leave after confirming
- Planned: after `querymt/mesh/leave`, the left mesh's peers are no longer listed (D8: `leave_iroh_scope`, `mark_left`).
- Implemented (found in the manual join/leave check of 7.2): the swarm dropped the mesh's routes and reconnects but kept the connection open. With LAN and iroh on, the LAN scope stays active and an unreachable LAN record is probed rather than skipped, so the inviter answered `GetNodeInfo` over the still-open iroh connection and stayed listed after every refresh. Leaving also left this node's records under the mesh in place, sent no `RouteRemoved`/`Expired` for the dropped peers, and returned before the swarm had applied it. Fixed: the swarm closes connections to peers nothing else keeps and announces the removed routes (`apply_iroh_scope_leave`), leaving withdraws the mesh's registrations and waits for the swarm (`leave_iroh_scope_applied`), and `list_remote_nodes` skips unreachable peers known only through left meshes (`is_left_mesh_peer`). `querymt/mesh/joined` now goes through `notify_all_clients` like the leave notification, so a stdio client hears it too.
- Why: the tests stopped at the runtime boundary (DEV-11) and so never listed nodes after a leave.
- Contradicts a requirement or design decision: yes, the previous code broke "its peers from that mesh SHALL no longer be listed"; the fix restores it. The spec now also says what happens to open connections, and adds `The inviter stays connected`.
- Status: resolved
- Ruling: resolved by tasks 10.1 and 10.2 below the listing; `list_remote_nodes` after a leave still needs coverage, by the manual check in 10.4 until a test lists nodes after a leave.

## DEV-19: Saved sharing kept left machines as offline rows; leave can forget it
- Ref: task 10.3; spec desktop-mesh-page / Leave mesh, Leave and forget sharing; spec mesh-invite-acp / Leave a joined mesh
- Planned: the Machines list no longer shows the left mesh's machines.
- Implemented: the Machines list also shows peers with saved sharing (`managed_peer_ids`) as offline rows, and leaving kept that sharing, so such a machine stayed listed as offline. Two options were weighed: list only managed peers that still share an active mesh (keeps the policy, needs per-peer scope in `managed_peer_ids`), or let the user forget them on leave. The second was chosen: the Leave confirmation offers an unticked "Forget sharing for machines only in this mesh"; the agent removes those grants (`forget_peer`; peers still reachable on the LAN or through another mesh keep theirs) and names them in `forgotten_peers`, advertised by `features.mesh_leave_forget`. Unticked, a machine with saved sharing stays an offline row until its sharing is cleared.
- Why: saved sharing is the owner's policy; removing it silently on leave would lose settings the user may want back after a re-join.
- Contradicts a requirement or design decision: no (additive request field, reply field and feature flag)
- Status: resolved
- Ruling: resolved by task 10.3 (user's choice of option 2).

## DEV-20: A leave is announced with `querymt/mesh/left`, not `nodesChanged`
- Ref: tasks 1.3, 10.5; spec mesh-invite-acp / Clients are told about a leave, Listeners are told; design.md D8
- Planned: the leave reuses the `querymt/mesh/nodesChanged` broadcast (D8).
- Implemented: `nodesChanged` names a peer that was discovered; the leave sent it with this node's own id and `change: "left"`, and the app answered it with a full, undebounced refresh on top of the re-read the leave reply already started (and of the debounced one the disconnected peers' `peerExpired` start). The leave now sends `querymt/mesh/left` `{ peer_id, mesh_id }` to every client, mirroring `querymt/mesh/joined`, listed in the capabilities' notifications. The app handles it as a membership change, and its own leave reply uses the same debounced re-read, so one leave is one refresh.
- Why: the payload described the wrong peer, and three refreshes for one action.
- Contradicts a requirement or design decision: yes, the earlier spec text named `querymt/mesh/nodesChanged`; the spec and D8 are updated. Leave is new in this change, so no released client depends on the old notification. The `peerExpired` forwarder exists only on the WebSocket path (`agent/src/acp/websocket.rs`): a WebSocket client that ignores `mesh/left` still sees the dropped peers' `peerExpired`, but a stdio client gets no peer events, so it must handle `mesh/left` to refresh and must not rely on `peerExpired`.
- Status: resolved
- Ruling: resolved by task 10.5.

## DEV-21: Call-graph review: one join per mesh, mesh names from the agent, restart and stale-answer fixes
- Ref: design.md D1, D2, D3, D8; spec mesh-invite-acp / Join keeps its result and is idempotent; DEV-2
- Planned: `control::mesh::join` checks `already_joined` and calls `join_mesh_invite`; the app keeps joined mesh names in `AgentRuntime::mesh_names`; the join resumes after a restart at the end of `connect`; the join request and its 45 s timeout run as two tasks.
- Implemented:
  - Agent: `join_mesh_invite` holds a per-mesh gate (`RemoteConnectGate`, the remote-connect single-flight gate, keyed by mesh ID) around its `already_joined` check and the admission, and `control::mesh::join` answers from the returned `MeshJoinOutcome` instead of checking again. A join that waits for one in flight finds the mesh joined. `joined_mesh_ids` is shared by join and inspect. Admission saves the invite's mesh name (`upsert_joined_mesh` takes it), and `querymt/mesh/status` reports it as the scope's `name`.
  - App: `mesh_names` is gone (the status names the mesh). The join request races its timeout in one task stored in the flow, so a timed-out or closed join stops waiting. The join resumes right after the capabilities are read (not after models and the session catalog), and fails with the reason when they could not be read. `Restarting` is entered only once the mesh switch has accepted (else the switch's reason shows), a disconnect of the agent ends a waiting join, and `Try again` after a process that did not exit waits for it (`connect_after_exit`). Preview answers carry a request number, so a late answer (even for text typed again) is dropped. A failure shows the agent's `data.error`, not "Internal error". The join's re-read goes through the debounced `on_mesh_membership_changed`, shared with `mesh/joined`. A closed Invite dialog's answer neither shows in the next one nor leaves it spinning. Links arriving before an agent queue (the first fills the dialog, the next waits in it). The wire log redacts invite links (join, inspect params; `createInvite` `url` and `qr_code`). `left: false` says the agent was not a member.
- Why: a client retrying after its timeout could spend a single-use invite twice and be told it was used up although the agent joined; names were lost on an app restart; several waits had no way out.
- Contradicts a requirement or design decision: no; the spec now states the single join per mesh and the scope name, and D8 the name source.
- Status: resolved
- Ruling: resolved.

## DEV-22: Review of the join/leave follow-up: peers saved from the wrong mesh, leave races, app queues
- Ref: tasks 10.6; spec mesh-invite-acp / Leave can forget saved sharing, Admission names only the mesh's members; spec desktop-mesh-page / Leave mesh; DEV-18, DEV-19, DEV-21
- Planned: leaving forgets only the peers of the left mesh; joining saves that mesh's peers.
- Implemented (found in a call-graph review):
  - Agent: the admitting node answered with its whole route table (`known_peer_ids`), and the joiner saved its whole route table too, so LAN peers and members of other meshes became peers of the joined mesh, and leaving it with forgetting could delete their sharing. Both sides now use only the mesh's members (`mesh_member_peers`; the joiner saves the inviter and the named peers). The bootstrap join (`join_mesh_via_invite`) reuses the running agent's admission instead of a copy, and the third `join_iroh_scope` of a join is gone. A failed save of a membership no longer leaves it `Active` in memory (`upsert_joined_mesh`, `update_known_peers` roll back like `mark_left`). A leave holds the same per-mesh gate as a join, so a rejoin cannot lose its publication tracking to it. Forgetting checks that the peer belongs only to left meshes under the same lock as the removal (`GrantStore::forget_left_mesh_peer`); peers it could not forget come back in `failed_peers`, and a repeated leave retries them. A teardown the swarm does not confirm (timeout, dropped acknowledgement) is reported as `unconfirmed` (`ScopeTeardown`), and still saved and announced with `mesh/left`: the membership change already happened, and suppressing the notification would leave clients showing a mesh the agent no longer holds.
  - App: a third link no longer replaces the one offered next (later links wait in `waiting_links` and are offered one at a time); a link that finds the signal queue full is kept and taken with the next signal; a reconnect no longer leaves the mesh (and pinned-list) refresh suppressed (the pending mark is per connection generation); `Try again` is offered only for failures that can succeed, and an invite with a preview past its `expires_at` is neither joined nor restarted for (an invite shown without a preview, `Preview::Blind`, is joined without that check, and the agent decides); the leave reply's `failed_peers` is shown, and the confirmation says machines with saved sharing stay as offline rows.
- Why: correctness of forgetting (sharing of unrelated machines could be deleted), and app states that never recovered.
- Contradicts a requirement or design decision: no (additive reply fields `failed_peers`, `unconfirmed`); the specs now state them.
- Status: resolved
- Ruling: resolved by task 10.6. Keeping an issued membership token for a retry when saving the admission fails was not done here; DEV-23 adds it.

## DEV-23: Review of the leave and join follow-up: cancelled waits, old saved peers, retries
- Ref: task 10.7; spec mesh-invite-acp / An unconfirmed leave is reported, Leave can forget saved sharing, Forgetting is checked, reported and retried, A join survives its caller; spec desktop-mesh-page / Leave mesh, Leave can forget sharing; DEV-22
- Planned: a leave and a join that run to their end.
- Implemented (found in a call-graph review):
  - Leave: the membership change and the withdrawal of what was published under the mesh are made before the bounded wait for the swarm (`MeshHandle::begin_leave_iroh_scope`, `PendingTeardown`), so a client that stops waiting leaves no publication mark that would keep a later join from publishing. A failed save of `Left` leaves publication untouched. `publish_mesh_scope` takes its mark back if its caller stops waiting.
  - Forgetting: candidates are the mesh's confirmed members (`MeshStateEntry::member_peers`, written by admission and by the routes of the mesh's scope; the inviter; admitted peers). Older versions saved every routed peer (LAN ones too) in each mesh's `known_peers`; those entries no longer count, so an offline LAN peer keeps its sharing (`is_forgettable_left_mesh_peer`). A route of the left mesh does not count as another way to reach a peer: a peer routed only through it while the teardown is pending is named in `pending_peers` and retried by the next leave with forgetting.
  - Join: the guard that undoes the early scope join waits for a membership save still in flight when its caller stops waiting, and keeps the scope if the membership was saved. A join of a mesh saved as joined but never published (this agent publishes its meshes) publishes it. An accepted admission whose save failed is kept in memory (`PendingAdmission`, inactive) and saved by the retry without a second admission request. It does not survive a restart: if the single-use invite was used up when its token was issued, retrying that invite after a restart is refused, and the user needs a new invite.
  - Startup: a configured invite of a mesh saved as left (with that invite) is neither dialed nor kept as a reconnect target, and its scope is not entered; a join restores it. A configured scope with an invite now has the ID its membership is saved under (`inviter:name`), not its `name`, so leaving it reaches the configured scope too.
  - Mesh-off invite preview: reads the state file of the configured identity (`querymt_remote::mesh_state_path`, the rule startup uses), still without opening it.
  - App: a leave whose forgetting failed (`failed_peers`, `pending_peers`) keeps the mesh ID (`forget_retry`), and the page offers `Retry forgetting` apart from the mesh rows (the left mesh is no longer one). The confirmation's text follows the forget choice. A `qmt://` link forwarded by a later instance is kept when the signal queue is full (`links::forward`), like one from the OS.
- Why: states that did not recover without a restart, and sharing deleted for machines never in the mesh.
- Contradicts a requirement or design decision: no (additive reply field `pending_peers`; additive saved field `member_peers`); the specs now state them.
- Status: resolved
- Ruling: resolved by task 10.7.

## DEV-24: Membership changes run to completion; published state and forget retries are derived, not tracked
- Ref: task 10.8; spec mesh-invite-acp / An unconfirmed leave is reported, Forgetting is checked, reported and retried by the agent, A route of the left mesh does not hold back forgetting, Membership changes run to completion; spec desktop-mesh-page / Leave can forget sharing
- Planned: DEV-23's guards for callers that stop waiting.
- Implemented: the guards of DEV-23 each patched one point where a join or leave could stop half way, and every review found another. Replaced by three rules:
  - A join or leave runs in a task of its own holding the mesh's gate (`join_mesh_invite`, `leave_mesh_scope`, `publish_mesh_scope`); a caller that stops waiting stops only waiting. Gone: the save-tracking half of the join guard (its detached `join_iroh_scope` could restore a mesh left meanwhile), `UnpublishOnDrop`, and the republish branch for a mesh saved but not published.
  - Whether the agent is published in a scope is read from the mesh's registrations (`local_mesh_actors_published`), which a leave's teardown removes. Gone: `published_mesh_scopes` (it could mark a scope added during the first publication as published without registering it, and a leave through `MeshRuntimeHandle::leave_iroh_scope` left it stale) and `SessionExports::forget_scope`. `ensure_mesh_published` fills in whatever is missing in every held scope.
  - The intent to forget is saved with the leave (`MeshStateEntry::forget_pending`, `mark_left_forgetting`), cleared once forgotten or by a rejoin, and retried by the agent when it starts. Forgetting no longer waits for the teardown: a route of the left mesh does not count as another way to reach a peer, so `pending_peers` is gone. Gone in the app: `forget_retry`, `retry_forgetting` and the `Retry forgetting` button (it could send a real leave, without confirmation, to a mesh joined again meanwhile).
  - Also: `mesh_peer_ids` counts `member_peers`, so replacing a mesh's `known_peers` cannot make a member of an active mesh forgettable; `leave_iroh_scope_applied` and `abort_iroh_scope_join_applied` are removed (tests use `begin_*`); a builder records the configured mesh identity also when the TOML has the mesh off; a link that arrives while older ones wait goes after them.
- Why: state recorded in several places drifted apart whenever a caller stopped waiting, and recovery depended on the client.
- Contradicts a requirement or design decision: yes, it replaces DEV-23's `pending_peers` reply field (never released) and the app's `Retry forgetting`; the specs now state the new behaviour.
- Status: resolved
- Ruling: resolved by task 10.8.

## DEV-25: Review of DEV-24: forgetting kept off the join path, membership evidence the node observed itself, left meshes stay left
- Ref: task 10.9; spec mesh-invite-acp / Joined meshes keep their name, Forgetting is checked, reported and retried by the agent, Admission names only the mesh's members, A left mesh stays left at start, Membership changes run to completion; spec desktop-mesh-page / Leave can forget sharing
- Planned: DEV-24's three rules.
- Implemented (each cause fixed where it lives, not per finding):
  - Forgetting is resumed only at start: `ensure_mesh_published` publishes and resumes, a join only publishes (`publish_held_mesh_scopes`), and `AgentMesh::join` no longer runs the start path. A rejoin therefore never removes the sharing of the mesh it joins. The intent to forget is saved before the first removal; when it cannot be saved nothing is removed and the leave fails.
  - Every admission runs in a task of its own (`admit_via_invite_on_runtime`), so the command-line join (`join_mesh_via_invite`) gets the same guarantee as the ACP join. A join of a mesh saved as joined holds it again from its saved peers (`MeshHandle::restore_iroh_scope`) without asking the inviter.
  - Membership evidence: another node's member list cannot be verified (an older inviter names every peer it knows), so a peer this node has reached over the LAN transport is saved (`MeshState::lan_peers`, `record_lan_peer`) and never forgotten or hidden as a left-mesh peer. A leave saves the peers routed in the mesh then, in the same write as `Left` (`mark_left_forgetting`), and a left mesh records no further members (`record_member_peers` is a no-op for it).
  - Start: a configured mesh with a saved membership that is not active is not restored, whichever invite is configured (`configured_mesh_was_left` replaces `configured_invite_was_left`, which let an older configured invite bring back a mesh rejoined with a newer one and then left). Swapping the configured invite no longer rejoins a left mesh; a join does.
  - The status names a membership saved without a name by its mesh ID (`invite::mesh_name_from_id`).
  - The app's waiting links are one `LinkQueue` value; tests use their own. The host moves waiting links into the signal queue after each signal (`links::refill`) instead of opening them at once, so a waiting link never opens before an older one still queued.
  - A LAN record whose save fails stays in memory (it only protects a peer) and its save is retried: by the next LAN record, by any other save, and before forgetting (`set_forget_pending` saves it even when the mark is unchanged). The swarm only tries the store's lock (`try_read`), so it never waits behind a save.
- Not changed: the route check stays outside the store lock (reachability is swarm state, not guarded by that lock, so a check under it decides nothing more), and "published" stays read from the registrations, which keep a failed publication's callback for the next re-registration pass instead of a second record.
- Why: review findings traced to forgetting running on the join path, admission run-to-completion living in one caller, membership taken from unverifiable lists, and the start path comparing invites instead of membership.
- Contradicts a requirement or design decision: yes, a changed configured invite no longer brings back a left mesh (the specs now state it).
- Status: resolved
- Ruling: resolved by task 10.9.
