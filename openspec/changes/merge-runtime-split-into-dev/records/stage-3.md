# Stage 3: merge `535779636` (#1379, mesh sessions not yet attached)

Previous point `d0af88356`; the branch side was `f39dbd6e1`. Command: `tools/gm merge --no-ff --no-commit -X find-renames=30 535779636`.

## Conflicts (task 4.1)

| File | Resolution |
|---|---|
| `Cargo.lock` | `dev`'s side plus `cargo metadata` (design D8). This first failed: `dev` bumps rusqlite to 0.44 (libsqlite3-sys 0.41) in this step, and the workspace hack of stage 2 still required 0.43, so two packages linked `sqlite3`. `dev`'s one-line hack edit (rusqlite 0.43 to 0.44) was applied first, then the lock resolved (rusqlite 0.44.0, libsqlite3-sys 0.41.0), and `cargo hakari generate` reported no further change. |
| `crates/workspace-hack/Cargo.toml` | as above (our side plus `dev`'s rusqlite line; hakari agrees) |
| `crates/agent-kernel/src/agent/handle/{core,send_agent_lifecycle,mod}.rs` | branch side (task 4.1); their non-conflicting `dev` hunks too (`ListedSessionOwner`, the `cfg(not(feature = "remote"))` calls), since they are rebuilt without `cfg` in 4.3. mergiraf merged `utils.rs` (`with_error_session_id` under `cfg(feature = "remote")`); also back to the branch side, the function lives in the mesh (below). |
| `crates/agent/src/profile_methods.rs` | branch side, with its non-conflicting `dev` lines (task 4.3 rebuilds them) |
| `crates/agent-mesh/src/node_manager.rs` | branch side (the handlers ask the owner runtime's method table); `dev`'s `ensure_delegate_session_owned` (merged without a conflict) reads bindings through the runtime's `SessionHost` list instead of `dev`'s `profiles` field, which the branch's state does not have, and both delegate handlers call it before asking the runtime, as on `dev` |
| `crates/agent-mesh/src/handle/remote_sessions.rs` | branch side (extension traits); `dev`'s edits to `remote_delegate_models` and `remote_set_delegate_model` applied (owner lookup errors and access/transport errors carry `sessionId`, through `with_error_session_id` and `delegate_owner_call_error`, both mesh-private here). `dev`'s owner decision (`remote_owner_for_open`, `RemoteOpenOwner`) is placed in 4.2 and 4.3. |
| `crates/agent-mesh/src/handle/remote_connect.rs` | 2 hunks in tests: `AgentRuntime::lookup_remote_session_actor(…, Some("another-peer"))`; the branch's full `LoadSessionRequest` path. The rest of `dev`'s edit (the listed-owner read on a first attach, the discovery-mode lookup with `expected_node: Option<&str>`, four tests) merged without a conflict; its references to `listed_session_owners` and `dev`'s module paths are adapted in 4.2 and 4.4. |
| `crates/agent-runtime/src/api/sessions.rs` | modify/delete; `dev`'s hint write is placed in `crates/agent-mesh/src/session_listing.rs` (4.2); deleted |

mergiraf: "Solved 1 conflict" (`utils.rs`, above).

## Work list (`git diff --stat d0af88356 535779636` over the paths of design D3 rule 2): 13 files

| `dev` file | Merged into | State |
|---|---|---|
| `crates/agent-runtime/src/agent/handle/core.rs` | `crates/agent-kernel/src/agent/handle/core.rs` | placed by hand (4.3) |
| `crates/agent-runtime/src/agent/handle/ext_profiles.rs` | `crates/agent/src/profile_methods.rs` | placed by hand (4.3) |
| `crates/agent-runtime/src/agent/handle/mod.rs` | — | `ListedSessionOwner` and the cache placed in `crates/agent-mesh/src/attachments.rs` (4.2) |
| `crates/agent-runtime/src/agent/handle/model_registry.rs` | (see 4.2) | |
| `crates/agent-runtime/src/agent/handle/remote_connect.rs` | `crates/agent-mesh/src/handle/remote_connect.rs` | resolved by hand (above, 4.2, 4.4) |
| `crates/agent-runtime/src/agent/handle/remote_sessions.rs` | `crates/agent-mesh/src/handle/remote_sessions.rs`, kernel (4.3) | resolved by hand |
| `crates/agent-runtime/src/agent/handle/send_agent_lifecycle.rs` | `crates/agent-kernel/src/agent/handle/send_agent_lifecycle.rs` | placed by hand (4.3) |
| `crates/agent-runtime/src/agent/handle/utils.rs` | `crates/agent-mesh/src/handle/remote_sessions.rs` (`with_error_session_id`) | placed by hand |
| `crates/agent-runtime/src/agent/remote/node_manager.rs` | `crates/agent-mesh/src/node_manager.rs` | resolved by hand (above) |
| `crates/agent-runtime/src/api/sessions.rs` | `crates/agent-mesh/src/session_listing.rs` | placed by hand (4.2) |
| `crates/agent/src/runtime_tests/handle/core_a.rs` | same | (4.4) |
| `crates/agent/src/runtime_tests/handle/core_b.rs` | same | (4.4) |
| `crates/agent/src/runtime_tests/handle/remote_ext.rs` | same | (4.4) |

Gate 1 after 4.1: the marker search and `git ls-files crates/agent-runtime` print nothing.

## The owner hint and the owner question in the mesh (task 4.2, design D6)

- **Cache**: `ListedSessionOwner` and `listed_session_owners: moka::sync::Cache<String, ListedSessionOwner>` are in `RemoteState` (`crates/agent-mesh/src/attachments.rs`), next to `node_cache`, with `dev`'s doc comments and bounds (8192 entries, 30 min TTL).
- **Write**: `crates/agent-mesh/src/session_listing.rs`, in the live-listing loop, before the `SessionInfo` is built, under `dev`'s condition (`live && !bookmark_owners.contains_key(...)`).
- **Read on a first attach** (`dev`'s cwd/title fill-in): `crates/agent-mesh/src/handle/remote_connect.rs`, through `self.remote_state()`.
- **Lookup**: `lookup_remote_session_actor` takes `dev`'s `expected_node: Option<&str>`. Without a node it skips this node's own actor and does not retry. `dev`'s discovery branch looked up `SessionActor`; on the branch sessions are published as `SessionGateway`, so it looks that up (as the branch's other branch already does). The trait declaration and the test caller at `remote_connect.rs:4631` take `Some(node_id)`.
- **Port** (`crates/agent-kernel/src/extension/endpoint_resolver.rs`):
  - new types `RemoteSessionOwner { Bookmarked(RemoteSessionBookmark), Discovered { node_id } }` (the kernel's form of `dev`'s `RemoteOpenOwner`, with `node_id()`), and `SessionOwnerLookupError { NotFound, MeshNotRunning, LookupFailed(String) }` (D6's one case "lookup failed or timed out"; first written as `Failed(String)` and `TimedOut`, changed in 4.4, below);
  - its `into_acp_error(session_id)` gives `dev`'s texts and codes (`-32002` for not found or no mesh, `-32603` with the resolver's message for a failed or timed-out lookup) with `message` and `sessionId` in the data;
  - new member `discover_session_owner(runtime, session_id) -> Result<String, SessionOwnerLookupError>`;
  - `load_remote_session` and `resume_remote_session` take `owner: RemoteSessionOwner` instead of a bookmark;
  - both types are re-exported from `extension`.
  - "Owner unreachable" and "access denied" are not lookup results: the load or resume that connects to the named owner reports them, as on `dev`.
- **Mesh implementation** (`crates/agent-mesh/src/endpoints.rs`):
  - `discover_session_owner`: the hint first; else no mesh, so `MeshNotRunning`; else the discovery lookup within `RemoteConnectReason::Open.connect_budget() / 3`, as `dev` does.
  - `load_remote_session` calls the mesh's `load_remote_session` (`dev`'s name; it was `load_bookmarked_remote_session`) in `handle/remote_session_load.rs`. That function opens by `owner.node_id()`, adds `sessionId` to open errors, and for a discovered owner re-reads the bookmark the attach recorded. It reads the store directly, because the kernel's `remote_owner_bookmark` is crate-private and the kernel already rejected a local/remote conflict.
  - `resume_remote_session` calls `resume_remote_loaded_session(session_id, node_id)` (`dev`'s name), with `sessionId` on the connect error.
- **Other implementor**: the scheduler's `NoMesh` test fixture (`crates/agent-scheduler/src/scheduler/mod.rs`) answers `MeshNotRunning` and takes the owner. The compiler named no other.
- `crates/agent-runtime/src/api/sessions.rs` deleted; the branch never had `agent/handle/mod.rs` under `crates/agent-runtime` in this merge.
- **`dev`'s four connect tests** (in the mesh's `remote_connect.rs`), adapted so the mesh's test target builds:
  - module paths (`crate::scope`, `crate::test_helpers::fixtures`, `querymt_agent_kernel::send_agent::SendAgent`, `querymt_agent_core::protocol::{LoadSessionRequest, ResumeSessionRequest}`);
  - the cache through `remote_state()`;
  - the first test publishes the session's gateway (`gateway_of(&actor)`), the type the branch publishes, where `dev` registered the actor.
  - They have not been run yet (task 4.4).
- **New `pub` kernel items** (for the stage commit message, design D3 rule 6; calling package `querymt-agent-mesh`, the implementor of the port): `RemoteSessionOwner` and `RemoteSessionOwner::node_id`, `SessionOwnerLookupError` and `SessionOwnerLookupError::into_acp_error`, the port member `EndpointResolver::discover_session_owner`.

Checked: `cargo check -p querymt-agent-mesh --all-targets` and `cargo check -p querymt-agent-scheduler --all-targets` exit 0 with no warning; `rg -n 'listed_session_owners|ListedSessionOwner' crates/agent-kernel crates/agent/src` prints nothing.

## The kernel and root side (task 4.3, design D6)

- **Kernel** (`crates/agent-kernel/src/agent/handle/core.rs`):
  - private `session_location_for_open`: this node's store first, then a local actor registered without a row (`!is_remote()`), then a profile binding (`self.session_binding`), then the bookmark; a session both local and bookmarked is rejected (`invalid_params`, "Session ID exists both locally and remotely", `sessionId` in the data), as on `dev`.
  - new `pub async fn AgentRuntime::remote_owner_for_open(session_id) -> Result<Option<RemoteSessionOwner>, Error>`: local is `None`; a bookmark is the owner; an unknown session goes to the port's `discover_session_owner`, whose error becomes `dev`'s text and code through `into_acp_error` (`dev`'s four cases: not found on any reachable peer and mesh not running as `-32002`, lookup failed and lookup timed out as `-32603`; `message` and `sessionId` in the data).
  - **No endpoint resolver** (the kernel's form of `dev`'s build without `remote`): `dev`'s two texts of `ensure_local_session_for_open`, both `RESOURCE_NOT_FOUND` with `sessionId`: "Session is owned by a peer, but this build does not support mesh sessions" for a bookmark, "Session not found locally" for an unknown id. An unknown id is an error here on `dev` too (`ensure_local_session_for_open` ran in `load`, `resume` and both delegate methods), so this is not a change of behaviour.
  - `load_session_unboxed` and the resume in `send_agent_lifecycle.rs` use it and pass the owner to the port.
- **Root** (`crates/agent/src/profile_methods.rs`):
  - both delegate methods trim `session_id` and reject an empty one (`dev`'s check);
  - `delegate_session_owner` is built on `remote_owner_for_open`; a discovered owner is connected first through the port's `connect_for_operation`, with `sessionId` added to the error. Without a resolver the kernel's two texts are the no-provider arms, as `dev`'s `ensure_local_session_for_open` was.
  - A peer's request (`NoForward`) is not passed on; the mesh's node manager checks ownership (`ensure_delegate_session_owned`) before answering it.
- **Open difference, asked of the user** (closed after the stage commit, see "Follow-up" below): the connect of a discovered owner in the delegate methods went through `connect_for_operation` (`OperationRecovery`, 10 s budget); `dev` uses `Open` (5 s).
- **New `pub` kernel item** (for the stage commit message): `AgentRuntime::remote_owner_for_open`, called by `querymt-agent` (the delegate-model methods).

Checked: gate 2 (`rg -n 'feature\s*=\s*"remote"' crates/agent-kernel/src`) prints nothing; `cargo t-kernel -E 'test(/session_operation|load|resume/)'`: 91 run, 91 passed; `cargo check -p querymt-agent --no-default-features` passes.

## `dev`'s acceptance tests and stage gates 3 to 7 (task 4.4)

- **`dev`'s tests of #1379**: `dev` added four test names (`git diff d0af88356 535779636`, new `fn` names that are in the oracle list), all in the mesh's `handle/remote_connect.rs`; none needs the root. `cargo t-mesh -E 'test(/first_load_and_resume_discover_the_listed_owner|first_load_reports_an_unreachable_listed_owner_without_bookmarking_it|first_load_distinguishes_lookup_timeout_from_an_unknown_id|local_session_wins_over_a_listed_owner_but_not_over_a_bookmark/)'`: 4 passed.
- **`remote_ext`**: `dev` added no case to `remote_ext.rs`; it changed two (`remote_delegate_child_reuses_session_listing_attach_and_bookmarked_load`, `remote_delegate_controls_reach_owner_and_preserve_revision_errors`) and one case each in `core_a.rs` (`test_profile_handle_does_not_bind_unknown_session_ids`) and `core_b.rs` (`test_querymt_session_set_delegate_model_rejects_invalid_targets`). The merged files build as `dev` wrote them.
- **Two branch tests adapted to `dev`'s new answer** (`crates/agent/src/runtime_tests/handle/remote_ext.rs`, module `peer_delegate_models`): `the_owner_refuses_a_peers_requests_with_these_answers` and `an_owner_without_profiles_refuses_with_these_answers` pinned the node manager's answer to a peer for a session the owner neither stores nor binds (`"ghost"`, `"any"`). `dev`'s `ensure_delegate_session_owned` now answers that before the request is read: `-32002` "Session not found on its mesh owner" with `sessionId`. The four assertions expect that (helper `not_owned`); the bound, empty-id and other cases are unchanged.
- **One merge error fixed** (`crates/agent/src/profile_methods.rs`, `handle_ext_set_delegate_model`): the empty-`session_id` check added in 4.3 ran for a peer's request too, so a peer got "session_id must be nonempty" instead of `owner_set_delegate_model`'s "session_id and agent_id must be non-empty strings". On `dev` the node manager calls `owner_set_delegate_model` directly. The check and the owner lookup now run only for a client's request (`!peer`). (The read side gives the same text either way.)
- **Gate 5 finding fixed** (`crates/agent-kernel/src/extension/endpoint_resolver.rs`): the kernel check counts the word `Mesh` (a public type of the mesh package) in string literals, and `dev`'s two texts "Mesh session owner lookup failed: …" and "Mesh session owner lookup timed out" were in the kernel. `Failed(String)` and `TimedOut` became one variant `LookupFailed(String)`, whose message the mesh writes (`crates/agent-mesh/src/endpoints.rs`, `discover_session_owner`); the client sees the same text and code (`-32603`), and `first_load_distinguishes_lookup_timeout_from_an_unknown_id` passes. The checker is unchanged.
- **Name list** (`tools/nextest-names.sh`, 6973 names): the four names are in it. One name of the branch head is gone: `local_session_has_no_attachment_state`, which `dev` renamed in #1379 to `local_session_wins_over_a_listed_owner_but_not_over_a_bookmark` (the same test, extended; `git diff d0af88356 535779636 -- crates/agent-runtime/src/agent/handle/remote_connect.rs`). 101 names of the oracle are still missing (later stages; checked at stage 6).
- **A transient hang, not the merge**: the first full `cargo t-agent` had 5 timeouts, all tests of the `it` binary that call `get_test_mesh()` (`member_mesh_join::{a_member_built_before_the_join_is_in_the_mesh_after_it, a_member_built_on_first_use_after_the_join_is_in_the_mesh, a_member_built_after_the_mesh_was_left_has_none}`, `handle_mesh_tests::added_remote_member_is_listed`, `root_mesh_tests::delegated_remote_session_is_not_listed_as_a_user_session`); they timed out again in parallel alone, passed serially (`-j 1`, about 2 s each), and then passed in parallel too, with no change to the code in between. The test helper (iroh on) and `querymt-remote` are unchanged since stage 2. The next full run passed 808 of 808 in 25 s.

| Gate | Command | Result |
|---|---|---|
| 1 | marker search; `git ls-files crates/agent-runtime` | print nothing |
| 2 | `rg -n 'feature\s*=\s*"remote"' crates/agent-kernel/src` | prints nothing |
| 3 | `cargo check -p querymt-agent --all-targets --features dashboard-server,oauth,zbus-secret-service,systemd-credentials,remote --keep-going` | no error (macOS: the `zbus-secret-service` and `systemd-credentials` paths are compiled out) |
| 4 | per affected package (kernel, mesh, scheduler, root): focused tests (4.3's kernel filter 91; the mesh's four; the root's `remote_ext`, `delegate_model` and `does_not_bind_unknown_session_ids` 38), `cargo fmt -p <package> -- --check`, `cargo cl-kernel`, `cl-mesh`, `cl-scheduler`, `cl-agent` | all pass, no warning |
| 5 | `python3 scripts/check-agent-kernel.py` | passed: 144 files, 48712 production lines (budget 48712), 2199 public items; `--write-api` diff is the six new items of 4.2 and 4.3; test-support items 167 (unchanged); DEV-252 row 3 |
| 6 | `cargo t-agent --no-run`; full `t-kernel`, `t-mesh`, `t-scheduler`, `t-agent` | build; 1311, 486, 44, 808 passed |
| 7 | `cargo hakari verify` | works correctly |

Gates 3 to 7 and clippy were run again after the `LookupFailed` change, with the same results.

## The boundary with resolved references (task 4.5)

- Fresh indexes of the uncommitted stage tree, built in parallel (373 s): `rust-analyzer scip crates/{agent-kernel,agent-mesh,agent-scheduler,agent} --output target/scip-stage3/{kernel,mesh,scheduler,agent}.scip` (rust-analyzer 1.100.1). The kernel and scheduler logs each have one `ERROR Bug: definition at … should have been in an SCIP document` (rust-analyzer's macro notice; the indexes are written).
- PyPI was unreachable, so the tool ran with `uv`'s cached `protobuf`: `uv run --offline --with protobuf scripts/arch-boundary.py --dir target/scip-stage3 --expect-zero 'kernel->mesh' --expect-zero 'kernel->root' --expect-zero 'kernel->scheduler' --expect-zero 'mesh->*' --expect-zero 'scheduler->*'`: exit 0.
- Edge counts (production code): one edge without a D1 edge, `kernel -> testkit` 78 references (10 module segments), all from in-file test modules of kernel files into the kernel's own `test_utils/` (`session_actor.rs`, `execution/tool_calls.rs`, `run_reconcile.rs`, `session_registry.rs`, `handle/session_operation.rs`, `control/capabilities_fixtures.rs`, `lib.rs`). The split change recorded the same 78 (`deviations.md`, the DEV entry at line 1594). `kernel -> mesh`, `kernel -> root`, `kernel -> scheduler`, `mesh -> *` and `scheduler -> *`: 0. No new feature-to-feature edge.
- `python3 scripts/check-agent-kernel.py`: passed; `references.mesh` 0 (allowance 0, no "lower" note; `--verbose` lists no mesh reference); ACP references 0.

## Commit, remerge diff, CI (task 4.6)

Merge commit `d08e4dad1` (parents `f39dbd6e1`, `535779636`), tagged `merge-stage-3` locally, pushed (`f39dbd6e1..d08e4dad1`).

`git show --remerge-diff HEAD --stat`:

```
 Cargo.lock                                         |   73 +-
 crates/agent-kernel/src/agent/handle/core.rs       |  220 +-
 .../src/agent/handle/send_agent_lifecycle.rs       |   64 +-
 crates/agent-kernel/src/agent/handle/utils.rs      |   15 -
 .../src/extension/endpoint_resolver.rs             |   98 +-
 crates/agent-kernel/src/extension/mod.rs           |    1 +
 crates/agent-mesh/src/attachments.rs               |   16 +
 crates/agent-mesh/src/endpoints.rs                 |   46 +-
 crates/agent-mesh/src/handle/remote_connect.rs     |   80 +-
 .../agent-mesh/src/handle/remote_session_load.rs   |   37 +-
 crates/agent-mesh/src/handle/remote_sessions.rs    |  400 +--
 crates/agent-mesh/src/node_manager.rs              |   51 +-
 crates/agent-mesh/src/session_listing.rs           |   11 +
 crates/agent-runtime/src/agent/handle/mod.rs       |  253 --
 crates/agent-runtime/src/api/sessions.rs           | 2682 --------------------
 crates/agent-scheduler/src/scheduler/mod.rs        |   12 +-
 crates/agent/src/profile_methods.rs                |   98 +-
 .../agent/src/runtime_tests/handle/remote_ext.rs   |   29 +-
 crates/workspace-hack/Cargo.toml                   |    2 +-
 .../records/stage-3.md                             |  111 +
 .../changes/merge-runtime-split-into-dev/tasks.md  |   14 +-
 .../deviations.md                                  |    1 +
 scripts/agent-kernel-allowance.json                |    2 +-
 scripts/agent-kernel-public-api.txt                |    6 +
 24 files changed, 597 insertions(+), 3725 deletions(-)
```

Three entries come from `--remerge-diff` merging with plain git, not from hand work: `crates/agent-runtime/src/api/sessions.rs` (2682 deleted) and `crates/agent-runtime/src/agent/handle/mod.rs` (253 deleted), where plain git keeps `dev`'s edited files at the old paths (their changes are in the mesh, 4.2), and `crates/agent-kernel/src/agent/handle/utils.rs` (15 deleted), `dev`'s `cfg(feature = "remote")` `with_error_session_id`, which is in the mesh's `handle/remote_sessions.rs`. `Cargo.lock` and `crates/workspace-hack/Cargo.toml` are the D8 regeneration. For review, the hand work of 4.2 and 4.3: `git show --remerge-diff merge-stage-3 -- crates/agent-kernel/src crates/agent-mesh/src crates/agent-scheduler/src crates/agent/src/profile_methods.rs crates/agent/src/runtime_tests/handle/remote_ext.rs`.

CI at `d08e4dad1` (`workflow_dispatch`, `-R querymt/querymt`):

| Workflow | Run | Result |
|---|---|---|
| Lint | [50377464543](https://github.com/querymt/querymt/actions/runs/50377464543) | success |
| Test Agent | [50377460154](https://github.com/querymt/querymt/actions/runs/50377460154) | Attempts 1 to 3 failed on the runners' network, before or outside our code: attempt 1 Detect (`git fetch`: `GnuTLS recv error (-110)`, `bad pack header`); attempt 2 Clippy (`similarity-core` git dependency: `SSL error`) and Standalone (lower) (`libp2p-iroh`: `failed to connect to github.com: Connection refused`); attempt 3 Standalone (lower) again (`ECONNREFUSED 140.82.114.4:443`). Attempt 4: Detect, Clippy, Standalone (upper, lower) success. Tests (attempts 2 and 4): `6993 tests run: 6993 passed, 29 skipped` (stage 2: 6990; +4 names of #1379, -1 for `dev`'s rename of `local_session_has_no_attachment_state`); fails only in the repository-knowledge check with the **same 29 findings** as the baseline (`diff` empty, both attempts). No failure the baseline does not have. |

## Follow-up after review (before stage 4)

The user reviewed stage 3 and agreed to these three answers.

- **Delegate-model connect matches `dev`.** The root connected a discovered owner through `connect_for_operation`, which runs as `OperationRecovery`: a 10 s budget instead of `dev`'s 5 s, a lookup stage of 3.3 s instead of 1.7 s, the client-visible timeout text "exceeded the 10000ms budget", and traces labelled `operation_recovery`. `dev`'s `delegate_session_owner` is in `agent/handle/remote_sessions.rs`, a mesh file by D3, so the connect moves to the mesh:
  - kernel port (`extension/endpoint_resolver.rs`): `remote_delegate_models` and `remote_set_delegate_model` take `owner: RemoteSessionOwner` instead of `node_id: &str`, as `load_remote_session` and `resume_remote_session` do (D6). No new `pub` item, kernel production lines unchanged (48712; the two doc comments are kept at their old length).
  - mesh (`endpoints.rs`, private `delegate_owner_node`): a bookmarked owner is its node; a discovered owner is connected with `ensure_remote_session_connected(session_id, Some(node), RemoteConnectReason::Open)`, its error wrapped by `with_error_session_id` with the trimmed id: `dev`'s code.
  - root (`profile_methods.rs`): `delegate_session_owner` and its inline copy of `with_error_session_id` are removed; the handlers pass `remote_owner_for_open`'s owner to the port.
  - scheduler test fixture: the two signatures.
  - Checked: `cargo t-agent -E 'test(/remote_ext|delegate_model|does_not_bind_unknown_session_ids/)'` 38 passed; full `t-kernel` 1311, `t-mesh` 486, `t-scheduler` 44, `t-agent` 808 passed; `fmt`, `cl-kernel`, `cl-mesh`, `cl-scheduler`, `cl-agent` clean; gate 2 prints nothing; gate 3 builds; kernel check passed (48712, 2199 public items); `cargo hakari verify` works.
- **Fork-time failure**: the explanation in `records/stage-1.md` is corrected. It is a deterministic defect of `dev`'s fork path (the bookmark's first insert takes the viewer's clock and the store keeps the first `created_at`), not a race. To be fixed in a separate pull request against `dev`.
- **D6's owner-lookup answers**: D6 lists "owner unreachable" and "access denied" among the lookup's answers; `SessionOwnerLookupError` has neither, because on `dev` too those are answered by the load or resume that connects, not by the lookup. The user confirmed the behaviour; D6's sentence is to be reworded when the change is next updated.

The user's go for stage 4: given after the review, with the follow-up above landing first.
