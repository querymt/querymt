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
