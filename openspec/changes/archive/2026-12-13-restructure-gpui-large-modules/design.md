# Design

## Context

See proposal.md (Why) for the numbers. Facts that shape the approach:

- `querymt-gpui` is one bin target with no library (`crates/querymt-gpui/src/main.rs`). All
  tests are inline `#[cfg(test)]` modules in that target (`cargo t-gpui` = nextest `--bins`).
  It must build for native and `wasm32-unknown-unknown`; native-only code is gated with
  `#[cfg(not(target_family = "wasm"))]`.
- The split pattern already exists: `crates/querymt-gpui/src/store/` holds 30 child module
  files, most of which add an `impl AgentsStore` block. The same holds
  for `QmtApp` (`src/ui/mod.rs` `QmtApp`, methods in about 25 `src/ui/*.rs` files) and
  `SessionPane` (`src/ui/session_pane.rs` `SessionPane`, rendering in
  `src/ui/session_view.rs`).
- Rust privacy makes moving code into a child module cheap. A child module (`store::x`)
  can read private fields and call private items of its parent (`store`). Moving an
  `impl AgentsStore { .. }` block from `store.rs` into `store/x.rs` needs no field visibility
  change. The fix-up is private methods called from sibling modules, which become
  `pub(super)`. The compiler reports each one (E0624). Moving a *type* is different: once
  `AgentRuntime` (16 private fields), `Persisted`, `OpenSessions` or `DelegateReferences`
  lives in `store/x.rs`, `store.rs` and the sibling modules can no longer see its private
  fields, so those fields need `pub(super)` too (E0616, D6).
- Analysis already done with the tools this design relies on, using a SCIP index built with
  `rust-analyzer scip crates/querymt-gpui` (about 4.5 minutes, 88k occurrences) and read with
  the `scip` CLI:
  - **Clusters in `store.rs`:** grouping functions by the `AgentsStore`, `AgentRuntime` and
    `Prefs` fields they touch gives the clusters in D5.
  - **Who reads the store:** 43 `AgentRuntime` fields and 36 `Prefs` fields are read outside
    `src/store*`. `AgentsStore::runtime` is private and `AgentsStore::runtime(&self, id)`
    returns `Option<&AgentRuntime>`, so the UI can read runtime state but never write it.
  - **Who writes it:** `AgentsStore.prefs`, `.configs`, `.launch` and `.requests` are `pub`.
    Writes from outside `src/store*` are almost all in inline tests and
    `src/film/mod.rs` (film harness setup). Text search is the source for writes:
    rust-analyzer's SCIP output marks definitions only, with no read/write roles.
  - **Long functions:** 22 functions are longer than 250 lines. The longest are
    `SessionPane::render_session` (829 lines) and `SessionPane::session_chrome` (793) in
    `src/ui/session_view.rs`, and `QmtApp::settings_providers` (747) in `src/ui/settings.rs`.
- `cargo modules structure` (cargo-modules 0.28.0) works on the crate. `cargo modules
  dependencies` printed an empty graph with exit code 0, so it cannot be relied on here.
  The SCIP check (D3) covers the item tree, so cargo-modules is at most an optional manual
  cross-check.
- `rust-toolchain.toml` pins `channel = "stable"` and does not list the `rust-analyzer`
  component. The analysis used the locally installed rust-analyzer 1.100.1.
- PRs land as merge commits, so commit hashes on a branch survive the merge.
- `crates/querymt-gpui/Cargo.toml` has an empty crate-level `[lints]` table and does not use
  `[workspace.lints]`. The root `Cargo.toml` has no `exclude` list.
- Seven OpenSpec changes are in progress, and the working tree has uncommitted edits in
  `src/ui/session_view.rs` and its neighbours. `session_view.rs` grew from 11,355 to 11,753
  lines while this change was being written.

## Goals / Non-Goals

**Goals:**

- Every split is behaviour-preserving, and this is proven by tools rather than by reading
  diffs: a SCIP equivalence check, the compiler on both targets, clippy and the existing
  tests.
- Moves are driven by compiler-grade data, not by regex or hand edits: item boundaries
  come from the rust-analyzer syntax tree (`ra_ap_syntax`) and the SCIP index, and
  visibility fix-ups come from rust-analyzer's `fix_visibility` assist (D3).
- After the change, no production file in the five targets is over its budget (D12), no
  function in them is over 250 lines, and the store's sub-states can be unit-tested
  without a `TestAppContext`.
- `git blame` stays useful across the moves.

**Non-Goals:**

- Rewriting logic while moving it. A move commit contains only moves and the visibility and
  import fix-ups the compiler asks for.
- Renaming public-in-crate items. Callers keep `crate::store::X` paths through
  re-exports; rewriting callers to the new paths is optional clean-up (D4).
- Splitting the `QmtApp` and `SessionPane` entities (see proposal Non-goals).

## Decisions

### D1. Every step has two commits: a pure move, then structural edits

Each file split is done in two kinds of commit:

1. **Move commit.** Items move to new modules. The only edits allowed are `mod`
   declarations, `use` and `pub use` lines, and visibility bumps the compiler requires.
   This commit is checked by the SCIP equivalence check (D3).
2. **Structural commit(s).** Sub-structs, accessors, extracted functions. These change
   symbols on purpose and are checked by the compiler, clippy and tests (D11).

Keeping them separate means a reviewer can approve the bulk of the change (the moves)
mechanically, and `git blame -C -C -M` follows lines across files. Move commits are listed
in a new root `.git-blame-ignore-revs` file. Their hashes are added after the PR merges
(PRs land as merge commits, so branch hashes survive; a rebase before merge would change
them). This helps most for lines that stay in the same file. GitHub's blame view does not
follow lines into new files, so for moved code `git blame -C -C -M` is the real aid.

PRs that carry move commits must land as merge commits, never squashed, or the separation
and the recorded hashes are lost.

*Alternative:* one commit per file that moves and restructures together. Rejected because
the equivalence check cannot tell a move from a change, and review falls back to reading
thousands of diff lines.

### D2. A standalone Rust tool, `gpui-restructure`

Location: `crates/querymt-gpui/tools/restructure/`. It is its own Cargo package with an
empty `[workspace]` table, so it is its own workspace root and not a member of the root
workspace. That table alone is enough: the root `Cargo.toml` does not change (no `exclude`
entry), and hakari, `cargo build` at the root and CI ignore the tool. It is dev-only and
never shipped. Because it is its own workspace, it builds into its own `target/`, which the
root `.gitignore` (`/target`) does not cover, so the tool directory gets its own
`.gitignore` with `/target`. Its `Cargo.lock` is committed (it is a binary).

Dependencies, all crate-local:

- `scip` (protobuf types for reading the index)
- `ra_ap_syntax` (lossless syntax tree: item ranges that include doc comments,
  attributes and `#[cfg]`, and the ranges of `use` items for the check)
- `lsp-server` (LSP message framing for the client) with `lsp-types` and `serde_json`
- `serde` and `toml` (plan files)
- `clap`, `anyhow`
- `similar` (diff output)

It runs the `rust-analyzer` binary from the rustup toolchain (`rust-analyzer` component)
as a subprocess. The `ra_ap_syntax` version is chosen to match that binary's release.

Subcommands:

| Command | What it does |
|---|---|
| `index [--target <triple>]` | Runs `rust-analyzer scip crates/querymt-gpui` (with a `--config-path` JSON that sets `cargo.target` for wasm) and writes `target/gpui-restructure/<rev>-<target>.scip`. |
| `report` | Prints the cluster table (functions, the fields they touch, sizes), external field reads and writes per type, functions over N lines, and file sizes split into production and test lines. This is the analysis used for this proposal, made reproducible. |
| `move --plan <plan.toml>` | Applies a move plan (D3) by driving rust-analyzer over LSP. |
| `check --before <a.scip> --after <b.scip> --plan <plan.toml>` | The SCIP equivalence check (D3). |

*Alternatives:*

- **Python scripts over `scip print --json`.** Quick (the analysis for this proposal was
  done that way), but the user asked for Rust tooling, and the `scip` crate reads the index
  directly. Python stays acceptable for throwaway queries during implementation, never as
  the path that moves code or proves a move.
- **cargo-modules only.** It cannot move code, `dependencies` returned an empty graph,
  and `structure` adds nothing the SCIP check (D3) does not already cover.
- **An `xtask` in the workspace.** It would add a workspace member and hakari churn for a
  one-off tool.

### D3. Moves are cut by syntax-tree ranges and proven by a SCIP equivalence check

**Move plan.** A TOML file checked into the change directory
(`openspec/changes/restructure-gpui-large-modules/plans/<file>.toml`). It records the
rust-analyzer version used for its indexes, and lists target modules and the items for
each, by SCIP symbol:

```toml
rust_analyzer = "1.100.1"

[[module]]
path = "store/requests"            # new file src/store/requests.rs
items = ["store/PendingRequest#", "store/parse_request().",
         "store/impl#[AgentsStore]receive_request().", ...]
```

`report --plan-skeleton` writes a draft from the clusters for a human to adjust. The
skeleton reads both the host and the wasm index: an item defined only under
`#[cfg(target_family = "wasm")]` exists only in the wasm index.

**Applying a plan (primary path: syntax-tree ranges).** Most clusters are not contiguous
(D5: requests spans 3 ranges of `store.rs`, connection and models 5 each), and
rust-analyzer's `extract_module` assist works on one selection. So the primary mover cuts
items itself. For each module, the tool:

1. Resolves each planned symbol to its definition in the SCIP index, then to the enclosing
   item node in the `ra_ap_syntax` tree of the source file. The node range includes doc
   comments, attributes and `#[cfg]`, so none are left behind.
2. Removes those ranges from the source file and writes them to the new module file, in
   source order. Methods of one type go into one `impl AgentsStore { .. }` block (an
   `impl` header and braces are the only new text).
3. Adds the `mod` declaration, `use super::*`-style imports and the `pub use` re-exports
   (D4) to the parent.

`cargo check` (host and wasm) then lists the private-access errors (E0624 methods, E0616
fields, E0603 items). For each, the tool sends a `textDocument/codeAction` request at the
error's position and applies rust-analyzer's `fix_visibility` assist. That assist produces
`pub(crate)`; the tool narrows it to `pub(super)` when every caller is under the same parent
module (D6). `cargo clippy --fix` (unused imports only) and `cargo fmt` finish the step.

**`extract_module`.** Not used (spike, task 3.2). On a contiguous run of two free items,
rust-analyzer 1.100.1's "Extract Module" kept the docs and attributes, but produced an inline
`mod modname { .. }` placeholder in the same file (a second assist is needed to make it a
file), bumped every item to `pub(crate)` instead of `pub(super)`, and added no `use` or
re-export in the parent, so the callers no longer resolved. The syntax-tree mover does the
same job for contiguous and non-contiguous runs alike.

**What the spike on `store/requests` changed in the design** (verified on a throwaway
worktree; plan in `plans/store-requests.toml`):

- `fix_visibility` has no answer for method calls (E0624) and for anything inside a macro
  call (`println!`, `format!`), and it handles fields (E0616, E0451). Where it has none,
  the tool puts the visibility at the definition rustc names in its `defined here` span,
  narrowed the same way.
- The mover itself bumps the visibility of moved top-level items (`pub(super)`, or
  `pub(in super::super)` for a module two levels down) and re-exports them from the parent
  with their original visibility, so no E0603 is left for the assist.
- Re-exports the parent no longer uses outside tests are removed, and those that only tests
  use get `#[cfg(test)]` (rustc's unused-import warnings, host and wasm, decide; `cargo
  clippy --fix` did not remove them).
- Plans carry a `source` (the module of the file) so that tests planned from an inline
  module map to `<module>/tests/..`.
- `check` also leaves out visibility qualifiers and `impl` headers (a split `impl` block adds
  a header naming the type again), compares impl-block symbols (`impl#[T]`) without their
  module path, and maps items defined inside a moved item and derived impls with the moved
  type.

**Pinned analyzer.** All indexes for one comparison must come from the same rust-analyzer
build. `index` records the version from the SCIP metadata (`tool_info`), and `check` refuses
to compare indexes with different versions or a version that differs from the plan's. If
the stable toolchain updates mid-change, the next step re-indexes its "before" state.

**The check passes when:**

- Every symbol in the old index maps to exactly one symbol in the new index. Symbols listed
  in the plan are mapped by replacing the module prefix (`store/impl#[AgentsStore]connect().`
  becomes `store/connection/impl#[AgentsStore]connect().`); all others must match exactly.
  New symbols are allowed only for new `mod` items and `pub use` re-exports. Local symbols
  (`local N`) and the known duplicate-symbol cases rust-analyzer reports (for example
  `quick/panel/BORDER.`) are compared per document by name and count.
- For every mapped symbol, the number of references is the same, and so is the set of
  enclosing definitions that reference it (after mapping). Occurrences inside `use` items
  (found with `ra_ap_syntax`) are left out on both sides: a move adds imports in the new
  module and `pub use` re-exports in the parent, and those are not behaviour. rust-analyzer's
  SCIP output has no import role, so the syntax tree is the only way to tell them apart.
- The check runs for the host index and for an index built with `cargo.target =
  wasm32-unknown-unknown`. This covers code under `#[cfg(target_family = "wasm")]`, which
  the host index does not see.

**Cost.** One index takes about 4.5 minutes, so a step that indexes host and wasm, before
and after, takes about 18 minutes. The "after" indexes of one step are reused as the
"before" indexes of the next when nothing else changed in between (same `HEAD` and a clean
tree).

```mermaid
flowchart LR
  A[index before<br/>host + wasm] --> B[move --plan<br/>syntax-tree ranges]
  B --> C[cargo check host + wasm<br/>fix_visibility loop]
  C --> D[clippy --fix imports<br/>cargo fmt]
  D --> E[index after<br/>host + wasm]
  E --> F{check<br/>SCIP equivalence}
  F -- pass --> G[cargo t-gpui / cl-gpui<br/>wasm check] --> H[move commit]
  F -- fail --> I[fix plan<br/>and re-run]
```

### D4. Old paths keep working through `pub use` re-exports

After a move, `store.rs` re-exports the moved items that are used outside `store`
(`pub(crate) use requests::{PendingRequest, ...}` with the item's previous visibility).
Callers in `src/ui`, `src/quick`, `src/session` and `src/film` therefore do not change in
the move commits. Rewriting callers to the new paths is optional. If it is done, it uses
`rust-analyzer ssr` with path-resolving rules (for example
`crate::store::PendingRequest ==>> crate::store::requests::PendingRequest`) in a separate
commit. The same applies to `ui/session_view` and the other UI splits, where moved items are
mostly private and few re-exports are needed.

### D5. Layout of `src/store/`

`store.rs` stays the module root (the crate uses `x.rs` + `x/`, not `mod.rs`). It keeps:

- the `AgentsStore` struct
- `StoreEvent`
- `AgentsStore::new`
- `save`, `persisted`
- the small read-only lookups used everywhere (`config`, `runtime`, `state`, `connected_ids`,
  `all_sessions`)
- the module list and the re-exports

New modules, from the field-touch clusters (approximate `store.rs` line ranges at the time
of indexing):

| Module | Contents |
|---|---|
| `store/types/{agent,model,session,mesh,provider}.rs` | Plain data and parsing with no store state: `AgentConfig`, `Endpoint`, `normalize_address`, `Model`, `find_model*`, `model_key`, `SessionSummary`, `Worktree`, `RemoteOwner`, `Attachment`, `Mesh*`, `ProviderAuth`, `Profile`, `parse_auth_status`, `parse_profiles` (60-660). |
| `store/requests.rs` | `PendingRequest`, form types, `parse_request`, `elicitation_content`, `permission_resolution`, the elicitation recovery helpers and `recover_elicitations`, and the request methods (`cancel_session_requests` … `answer_elicitation`, `on_elicitation_notification`) (655-1250, 4451-4780, 5504-5602). |
| `store/runtime.rs` | `AgentRuntime`, `OAuthFlow`, `ChildList`, `ConnState` and their impls (1255-1620). |
| `store/prefs.rs` | `Prefs`, `QuickPrefs`, `QuickPosition`, `DiffLayout`, `PickerLayout`, `SendShortcut`, `ImageSendMode`, `AppearanceVersion`, lenient deserializers, and the pref setter methods (1620-1985, 2600-2935). |
| `store/persist.rs` | `Persisted`, `state_path`, `load_persisted`, `save_persisted`, `persisted_*`, `seed_configs`, `local_qmtcode_seed`, `startup_state`, `reset_app_data`/`reset_with_seeds`, plus `seed_tests` (1988-2214, 2933-2980). |
| `store/connection.rs` | `connect`, `stop_process`, `connect_after_exit`, `still_exiting`, `disconnect`, `refresh*`, `live`, `fail`, `schedule_reconnect`, `on_incoming`, `load_details`, `load_extras`, `ext`, `reconnect_delay` (2984-3036, 3385-3723, 5119-5359, 5604-5820, 6136-6291). |
| `store/models.rs` | Model loading (`ModelsRead`, `ModelsAnswer`, `fetch_models`, `parse_models`, `hydrate_model_info`, `refresh_models`, `reload_models`, `load_models`) and picks (`mode_pick`, `launch_model`, `note_pick`, `recent_models`, `choose_launch_model`, `session_model*`, `apply_session_model`, `follow_mode`) (2461-2525, 2645-2676, 3040-3112, 4223-4381, 5824-5955). |
| `store/catalog.rs` | `set_pinned`, `remember_recent_session`, `delete_session`, `load_children`, `set_lifecycle`, `merge_sessions`, `fetch_session_page(s)`, `schedule_sessions_refresh`, `root_scope`, page constants (2690-2857, 4383-4448, 5362-5502). |
| `store/references.rs` | `DelegateReferences`, `session_reference`, `reference_on`, `*_delegate_references`, `known_reference_pin`, `*reference_glance*` (4785-5117, 5412-5422). |
| `store/hub.rs` | `OpenSessions`, `live_session`, `any_session_loading`, `link_for`, `rebind_sessions`, `with_session`, `adopt`, `open`, `on_session_event`, `quota_host`, `send_prompt`, `set_session_option`, `undo/redo_workspace` (2242-2249, 3964-4313). |
| `store/launch.rs` (existing) | Receives `AgentsStore::launch` (233 lines) and `LaunchState`. |
| `store/invites.rs` | Invite methods (3144-3263). |
| `store/auth.rs` | Provider API keys, auth method and OAuth (3265-3381). |
| `store/wire.rs` | `config_options`, `update_options`, `apply_option_value`, `find_option`, `percent_encode`, `load_error_report`, `json_size`, `prompt_content`, `strs`, `str_at` (5960-6134). |
| `store/tests.rs` | The current `mod tests` of `store.rs`, then split per module in the structural phase. |

Expected result: `store.rs` around 400 lines, no new module over about 1,100.

### D6. Visibility rules for moved code

- Fields of a type that stays in its module keep their visibility in move commits; child
  modules already see them. This covers `AgentsStore`, which stays in `store.rs`.
- Private fields of a type that moves into a child module (`AgentRuntime` in task 4.4,
  `Persisted`, `OpenSessions`, `DelegateReferences`, `Prefs`) become `pub(super)` where
  the parent or a sibling uses them. This is a visibility bump the compiler asks for
  (E0616), so it is allowed in a move commit. The structural phase (D7, D8) narrows them
  again where it can.
- A private method called only from its new module stays private. One called from a
  sibling under `store` becomes `pub(super)`. It becomes `pub(crate)` only if it is already
  called outside `store`; the tool's narrowing pass enforces this.
- New items use `pub(crate)`, following the crate's guidance; `pub` on existing items is not
  touched in move commits.

### D7. `AgentsStore` sub-states are plain structs; side effects stay on the store

In the structural phase, each cluster whose state is independent becomes an owned struct.
Its methods take `&mut self` and return what happened. They never take
`Context<AgentsStore>`, never spawn tasks and never send RPC.

| Struct | Owns | Pure operations |
|---|---|---|
| `requests::Requests` | `Vec<PendingRequest>` | receive, resolve, trim, retire, reconcile, set draft |
| `prefs::Prefs` | (already a struct) | pref setters move onto it (`note_pick`, `set_launch_mode`, workspaces, quick prefs) |
| `references::DelegateReferences` | (already a struct) | lookups and glance cache |
| `hub::OpenSessions` | (already a struct) | key/entity bookkeeping |

The `AgentsStore` method becomes a thin wrapper: call the sub-state, then do the side effects
(`cx.notify()`, `self.save()`, RPC answers, `cx.emit`). Benefit: the request, pick and
reference logic gets plain `#[test]`s without `TestAppContext`, and the store methods shrink
to orchestration.

`OpenSessions` is the exception to "GPUI-free": it holds `WeakEntity<OpenSession>` and
`Subscription` values, which only exist inside a GPUI app. Its methods still never take
`Context` or spawn, but its tests (stale weak entries, re-keying) create entities and so
keep `TestAppContext`. Making it generic over the handle type only to avoid that is not
worth the indirection.

*Alternative:* separate GPUI entities per sub-state. Rejected: it changes the event and
notify flow the UI depends on (one store entity to observe) and would be a behaviour change.

### D8. `AgentRuntime` fields grouped into sub-structs; reads stay direct

`AgentRuntime`'s ~65 fields are grouped by owner:

- **`Connection`:** `state`, `rpc`, `tasks`, `generation`, `reconnect_attempt`, `exit`,
  `pid`, `connected_at`, `busy`, `capabilities`, `agent_title`, `agent_version`, `wire`, `log`
- **`Catalog`:** `sessions*`, `catalog_loading`, `session_pending`, `session_errors`,
  `children`, `title_order`, `refresh_scheduled`, `pins_refresh_scheduled`,
  `can_delete_sessions`, `can_fork_sessions`
- **`ModelsState`:** `models*`, `model_errors`, read counters, `recipes`
- **`MeshState`:** `mesh`, `mesh_nodes`, `mesh_invites`, `managed_peers`, `sharing`,
  `peer_labels`, invite fields, `mesh_refresh_scheduled`, `remote_usage_wake`
- **`AuthState`:** `providers`, `mcp_servers`, `providers_*`, `accounts`, `oauth`,
  `profiles`, `active_profile`

Because the UI only ever holds `&AgentRuntime` (the only `&mut` accessor, `live`, is
private), plain fields cannot be mutated from the UI. Interior mutability is the gap:
`rpc: Option<Rc<RpcClient>>` can send requests through a shared reference. The UI does not
read `rt.rpc` today (sessions use their own `SessionLink`), so `rpc` becomes private to the
store. `wire: Rc<WireLog>` stays readable because the log view (`src/ui/log_view.rs`)
reads it.

The sub-structs expose `pub(crate)` fields for reading, and UI reads change from
`rt.sessions` to `rt.catalog.sessions`, not 43 hand-written getters. Today 50 of the 66
fields are `pub`; fields that only the store uses become private. The rewrite is done in
two passes:

1. `rust-analyzer ssr '$rt.sessions ==>> $rt.catalog.sessions'`, one rule per field
   (SSR resolves the field, so other types' `sessions` fields are not touched). The rename
   request cannot insert a path segment, so it is not used.
2. `cargo check` for what SSR does not rewrite: `AgentRuntime { .. }` struct literals,
   destructuring patterns and macro bodies. These are fixed by hand, guided by the
   compiler errors.

Capability queries already have methods (`supports_method`, `feature`, `can_pin`, …); the
30 direct `capabilities` reads move to those methods where one exists.

### D9. Writable `pub` fields on `AgentsStore` become private

`prefs`, `configs`, `launch` and `requests` become private, with `prefs()`, `configs()`,
`launch_state()` and `requests()` getters (`launch()` is taken by the method that starts a
session). Writes go through the existing mutators
(`update_prefs`, `set_*`). The film harness (`src/film/mod.rs`) and inline tests get one
`#[cfg(test)] pub(crate) fn prefs_mut(&mut self) -> &mut Prefs` (and the same for
`configs`), because they intentionally set state without saving or notifying. This is what
makes the guardrail real: the compiler, not review, prevents new direct writes from UI code.

### D10. Layout of the UI splits

**`src/ui/session_view.rs`** becomes `src/ui/session_view.rs` (module root, `SessionPane`
`Render` impl, constants, re-exports) plus `src/ui/session_view/`. `tool_cards.rs` already
exists there.

| Module | Contents |
|---|---|
| `render_ctx.rs` | `RenderCtx`, `Density` and their impls |
| `transcript.rs` | `Transcript`, `ScrollProbe`, `sample_transcript`, `Row`, `RowSpec`, `Part`, `transcript_rows`, `render_row` |
| `tools.rs` | Tool naming and preview helpers (`tool_label` … `arg_preview`, the tool lists), `render_tool`, `truncation_strip`, pills, `attached_content`, `shell_plain`, skill and delegate content, `scroll_area`/`FadingScroll`, card frame helpers |
| `work.rs` | `WorkPlan`, `work_blocks`, `work_header`, reasoning (`render_reasoning`, `reasoning_title`), `render_work`, `render_block` |
| `items.rs` | `render_item`, `agent_message`, `row_frame`, `turn_actions*`, user attachments, `render_command`, `render_compaction`, `render_failure`, front matter and expansion |
| `chrome.rs` | `session_chrome` (split, D11), `reconnect_notice`, `mcp_notice`, `model_picker_button`, `run_labels`, `RunLabels`, `mode_name`, `delegate_option_row`, `activity`, `detached_notice_text` |
| `composer.rs` | `session_composer`, `session_options_panel`, `options_control`, `composer_actions`, `segmented`, `usage_ring`, `readiness`, `send_session_prompt`, `cycle_session_mode` |
| `body.rs` | `render_session` (split, D11) |
| `<module>/tests.rs` | The ~4,000 lines of inline tests, each moved together with the module it tests (`transcript/tests.rs`, `tools/tests.rs`, `items/tests.rs`, `chrome/tests.rs`, `composer/tests.rs`) |
| `test_support.rs` | `#[cfg(test)]` rigs shared by those tests |

Tests are children of the module they test, not a sibling `tests/` tree. A child sees its
parent's private items. A sibling `session_view/tests/` would lose access to every private
helper that moves into `transcript.rs` and the other new modules, and each helper would need
`pub(super)` only for tests. The store follows the same rule (task 5.6).

**`src/ui/model_picker.rs`:** tests go to `model_picker/tests.rs` (plus `tests/` per area if
that file stays over budget). `sections`, `rows`, `model_row` and `pinned_list` move to
`model_picker/rows.rs`, `search` to `model_picker/search.rs`, and `card` and
`reasoning_footer` to `model_picker/card.rs`. `recipes.rs` already exists.

**`src/ui/mesh_sharing.rs`:** tests go to `mesh_sharing/tests.rs`. `SharingPage` and
writes go to `mesh_sharing/state.rs`. `peer_row` and `render_machine_modal` go to
`machines.rs`. `sharing_panel`, `outgoing_editor`, `save_bar`, `capability_row`,
`add_provider_menu`, `custom_editor` and `provider_row` go to `providers.rs`.
`render_share_models_modal` goes to `models_modal.rs`. `quota_line`, `quota_editor`,
`save_quota` and `idle_limits` go to `quota.rs`.

**`src/ui/keys.rs`:** tests go to `keys/tests.rs`. Actions, keybindings and `on_shortcuts`
stay in `keys.rs`. The command palette (`run_palette`, `render_palette`, `palette_view`,
`palette_groups`, `slash_group`, `session_groups` and their row types) goes to
`keys/palette.rs`.

These layouts are drafts generated from the cluster report. The plan TOML for each file is
reviewed before its move commit, and a cluster may move between modules then without
changing this design.

### D11. Long functions are split with `extract_function`, one region per call

The 800-line render functions are long builder chains with closures. They are split by
UI region (header, transcript area, request cards, dock, composer area, overlays), using
rust-analyzer's `extract_function` assist on one region at a time. The new functions take
`&mut self`, `window` and `cx` (and `&RenderCtx` where the region needs it), and return
`impl IntoElement` or `AnyElement`. Each extraction is its own commit, checked by the
compiler, `cargo t-gpui` (including the frame-cost and golden transcript tests in
`session_view`) and a film or screenshot comparison where the region is covered by a scene.

Target: no function over 250 lines in the five files. Elsewhere in the crate, the remaining
offenders get `#[expect(clippy::too_many_lines, reason = "...")]` (D12) and are left for
later.

*Alternative:* turn regions into separate `RenderOnce` components. That is a bigger design
change with element-identity and state implications, so it is left to the follow-up that
splits `SessionPane`.

### D12. Guardrails: clippy for functions, a test for files and impls

1. **Function length.** `crates/querymt-gpui/Cargo.toml` `[lints.clippy]` gets
   `too_many_lines = "warn"`, and `crates/querymt-gpui/clippy.toml` sets
   `too-many-lines-threshold = 250`. CI already runs clippy with `-D warnings`. Clippy
   counts code lines only (no blank or comment lines) and, because `cl-gpui` uses
   `--all-targets`, includes test functions. So the offender list comes from clippy's own
   output, not from `report`'s SCIP ranges, and differs from the 22 functions in the
   proposal. Each offender gets `#[expect(clippy::too_many_lines, reason = "split pending:
   restructure-gpui-large-modules")]`. `expect` fails once the function is fixed, so the
   list only shrinks.
2. **File size and ownership.** Clippy has no file- or module-length lint
   (`too_many_lines` only measures one function body, so a 7,000-line file of 200-line
   functions passes it), and rustfmt has none either. A unit test `source_budget` in the
   bin target (`src/source_budget_tests.rs`, `#[cfg(test)]`) walks `src/` with `std::fs`.
   - **Production lines** are a file's lines minus test code. Test code is whole files
     (`tests.rs`, `*_tests.rs`, `test_support.rs`, files under a `tests/` directory) and the
     bodies of inline `#[cfg(test)] mod name { .. }` blocks, found by brace matching that
     skips string and char literals and comments. `#[cfg(test)] mod name;` declarations
     are one line and do not start a test region. (A "last top-level `#[cfg(test)]`" rule
     does not work: `store.rs` declares `#[cfg(test)] mod open_tests;` near the top, and
     `session_view.rs` has 12 separate top-level `#[cfg(test)]` items.)
   - It fails when a production file exceeds 2,000 lines, unless the file is in the
     exceptions table. An exception's ceiling is the file's production size when the test
     lands plus 500 lines of headroom, so the seven in-flight changes can keep adding to
     these files until their split lands.
   - It also fails when an excepted file is more than 500 lines below its ceiling, with a
     message to lower the ceiling (or remove the exception once under 2,000). That makes
     it a real ratchet: ceilings follow the files down and never up.
   - It fails when `impl AgentsStore` appears outside `src/store.rs` and `src/store/`.

   It runs in `cargo t-gpui` locally and in CI, with no new workflow step.
3. **Ownership by privacy.** D9 makes direct writes to store state from UI code a compile
   error.

*Alternatives:*

- **Dylint custom lints.** They need a nightly toolchain pinned per lint library, a separate
  `cargo dylint` build and run in CI, and maintenance on rustc internals for each lint. The
  rules needed here are covered by privacy (writes), clippy (function length) and a
  50-line test (file size, impl location). Revisit Dylint only for a rule that needs type
  information none of those have.
- **A shell `wc -l` step in `test-gpui.yml`.** Rejected: it doesn't run locally with
  `cargo t-gpui`.
- **Clippy for file size.** Not possible: clippy has no file-length lint (see 2 above).

### D13. Order and landing

Store first: it has the most in-flight readers and benefits most from D7–D9. Then the three
smaller UI files, whose test moves are trivial and land quickly. `session_view` goes last,
because it has uncommitted edits in the working tree today and is touched by most in-flight
UI changes.

Each move commit is prepared against current `main` right before landing, because a plan is
by symbol and can be regenerated in minutes (index about 5 minutes, move, check). A branch
that conflicts later rebases by re-applying its hunks to the new file. `git log --follow`
and `git blame -C -C -M` show where lines came from.

## Risks / Trade-offs

- [The syntax-tree mover leaves doc comments, attributes or section comments behind, or
  splits a `#[cfg]` pair] → Item ranges come from `ra_ap_syntax` nodes, which include docs
  and attributes. Free-standing section comments between items are reviewed in the plan
  diff. The spike (task 3.2) runs on `store/requests` (fewest external readers) first, and
  the SCIP check plus the wasm build catch a lost `#[cfg]`.
- [The host SCIP index misses wasm-only code] → Second index with `cargo.target =
  wasm32-unknown-unknown`, plus `cargo check -p querymt-gpui --target
  wasm32-unknown-unknown` per step and the release web build in CI.
- [Symbol strings change for reasons other than the move (rust-analyzer version, duplicate
  symbol warnings, fn-local items)] → `rust-toolchain.toml` floats on `stable` and does not
  list `rust-analyzer`, so the toolchain cannot pin it. Instead, plans record the version
  and `check` refuses mismatched indexes (D3). Compare locals and known duplicates per
  document by name and count, and record any allowed difference in the plan file.
- [Indexing cost: about 18 minutes per move step (D3)] → Reuse each step's "after" indexes
  as the next step's "before" indexes; index host and wasm in parallel.
- [A move PR is squash-merged, losing the move/structure split and the recorded blame
  hashes] → Move PRs land as merge commits (D1); blame hashes are added after merge.
- [`source_budget` breaks in-flight branches] → 500 lines of headroom per exception (D12).
- [Merge conflicts with seven in-flight changes] → One file per PR, pure-move commits
  regenerated just before merge, and `session_view` last (D13).
- [Extracting render functions changes element IDs or closure capture and so changes
  behaviour] → Only `extract_function`, which keeps the expression tree. Element IDs are
  string literals and do not change. Frame-cost, scroll and golden tests in `session_view`
  plus a film or screenshot check on covered regions.
- [Re-exports hide the new structure and nobody updates callers] → Accepted for this change
  (D4). The optional `ssr` path rewrite is a task that can run any time.
- [The knowledge index and "design Dn" citations point at moved code] → Update notes in the
  same PR as each move and run the repository knowledge check.

## Migration Plan

No runtime migration: the persisted state file and wire formats are unchanged (`Persisted`
moves file, not shape; `seed_tests` and `old_prefs_load_*` tests move with it and keep
guarding the format). Rollback is reverting the PR for that file. Because each file lands
separately, a revert does not affect the other splits.

## Open Questions

- The exact budget numbers (2,000 lines per file, 250 per function, 500 lines of headroom)
  can be tuned once the splits show their natural sizes; this changes the constants, not
  the approach.
