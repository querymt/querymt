# Tasks

This change has no spec delta (`skip_specs: true`): every task preserves behaviour, and the
existing `querymt-gpui` tests are the regression suite. Per-step verification, called
**the gate** below, runs in this order:

1. `cargo check -p querymt-gpui`
2. `cargo check -p querymt-gpui --target wasm32-unknown-unknown`
3. focused `cargo nextest run -p querymt-gpui --bins -E 'test(/<filter>/)'`
4. `cargo t-gpui`
5. `cargo fmt -p querymt-gpui -- --check`
6. `cargo cl-gpui`

The tool's own tests run with
`cargo nextest run --manifest-path crates/querymt-gpui/tools/restructure/Cargo.toml`.

## 1. Restructure tool: index and report

- [x] 1.1 Create `crates/querymt-gpui/tools/restructure/` as a standalone package (`gpui-restructure`, own empty `[workspace]` table, deps `scip`, `ra_ap_syntax`, `lsp-server`, `lsp-types`, `serde`, `serde_json`, `toml`, `clap`, `anyhow`, `similar`; design D2), with a tool-local `.gitignore` containing `/target` and a committed `Cargo.lock`. Verify `cargo build --manifest-path crates/querymt-gpui/tools/restructure/Cargo.toml` succeeds, `cargo metadata --format-version 1 | jq '.workspace_members'` at the root does not list it, the root `Cargo.toml` is unchanged, and `git status` shows no files under the tool's `target/`.
- [x] 1.2 Implement `index [--target <triple>]` (runs `rust-analyzer scip crates/querymt-gpui`, using `--config-path` with `cargo.target` for wasm, and records the rust-analyzer version from the SCIP `tool_info`). Verify it writes host and `wasm32-unknown-unknown` indexes under `target/gpui-restructure/`, that both carry the same recorded version, and that the wasm index contains a symbol defined only under `#[cfg(target_family = "wasm")]` (for example in `src/main.rs` `web`).
  - Run: `gpui-restructure index` and `index --target wasm32-unknown-unknown` (about 5 minutes each, in parallel): both indexes carry `1.100.1 (20ddd0171 2026-11-25)`; `web/start().` (`src/main.rs`, `cfg(target_family = "wasm")`) is defined only in the wasm index. `index` also saves the `use` item line ranges next to each index (`<index>.uses.json`; `uses <index>` redoes it) because `check` needs them after the sources have moved.
- [x] 1.3 Implement `report` (field-touch clusters per function, external field reads per type, functions over N lines, production vs test lines per file) with unit tests on a small fixture index, and verify it reproduces the proposal's figures: 365 `AgentsStore` methods, 43 external `AgentRuntime` fields, 22 functions over 250 lines.
  - Run: `gpui-restructure report`: 365 `AgentsStore` methods and 22 functions over 250 lines match the proposal. External `AgentRuntime` field reads are **42** of 66 fields, not 43, on host, wasm and the union of both (cross-checked with `scip print --json | jq`); the proposal's 43 was off by one, or counted at another commit. Tool tests: 16 pass (`cargo nextest run --manifest-path crates/querymt-gpui/tools/restructure/Cargo.toml`).
- [x] 1.4 Implement `report --plan-skeleton <file>` emitting a move-plan TOML (design D3: `rust_analyzer` version plus modules and items) from the clusters of both the host and the wasm index, with a unit test that parses the emitted TOML back. Verify the skeleton for `src/store.rs` lists the D5 modules and includes at least one wasm-only item, if `store.rs` has any.
  - Run: `gpui-restructure report --plan-skeleton <file>` lists all 19 D5 modules (22 items stay in `store.rs`: the struct, `StoreEvent`, `new`/`save`/lookups). The host and wasm inventories of `src/store.rs` differ only in function-locals, so `store.rs` has no wasm-only item; the wasm-only case is covered by the unit test `wasm_only_items_are_included`.

## 2. Equivalence check and guardrails (ratchet first)

- [x] 2.1 Implement `check --before --after --plan` (symbol mapping by plan prefix, reference counts and enclosing definitions per symbol with occurrences inside `use` items left out, locals and known duplicates by name and count per document, and a refusal to compare indexes whose rust-analyzer versions differ from each other or from the plan; design D3). Unit tests: `identical_indexes_pass`, `planned_move_passes`, `planned_move_with_new_imports_and_reexports_passes`, `unplanned_symbol_change_fails`, `changed_reference_count_fails` and `mismatched_analyzer_versions_are_refused`. Verify with the tool's nextest run.
  - Run: `cargo nextest run --manifest-path crates/querymt-gpui/tools/restructure/Cargo.toml`: 22 passed (includes the six named tests). `check` of the real host and wasm indexes against themselves with an empty plan reports equivalent (3 s each).
- [x] 2.2 Add `too_many_lines = "warn"` under `[lints.clippy]` in `crates/querymt-gpui/Cargo.toml` and `crates/querymt-gpui/clippy.toml` with `too-many-lines-threshold = 250`. Take the offender list from `cargo cl-gpui`'s own output (it counts code lines only and includes test functions; design D12), not from `report`. Put `#[expect(clippy::too_many_lines, reason = "split pending: restructure-gpui-large-modules")]` on each offender. Verify `cargo cl-gpui` passes.
  - Run: `cargo cl-gpui` (clippy `--all-targets -D warnings`) reported 18 offenders (listed via `--message-format=json`); each got `#[expect(clippy::too_many_lines, reason = "split pending: restructure-gpui-large-modules")]`. `cargo cl-gpui` and `cargo fmt -p querymt-gpui -- --check` pass.
- [x] 2.3 Add the `source_budget` test (design D12): production lines exclude whole test files and the bodies of inline `#[cfg(test)] mod name { .. }` blocks, but not `mod name;` declarations. The budget is 2,000 production lines, with an exceptions table whose ceilings are today's production sizes plus 500 lines. The test also fails when an excepted file is more than 500 lines below its ceiling, and when `impl AgentsStore` appears outside `src/store*`. Add unit tests for the line counter: `cfg_test_mod_declaration_is_not_a_test_region`, `inline_test_mod_body_is_excluded`, `braces_in_strings_and_comments_are_ignored`. Verify `cargo nextest run -p querymt-gpui --bins -E 'test(/source_budget/)'` passes. Also check locally, without committing, that it fails when an excepted file passes its ceiling and when its ceiling is raised by 501 lines.
  - Run: `cargo nextest run -p querymt-gpui --bins -E 'test(/source_budget/)'`: 5 passed (the budget test, the three named counter tests and `impl_agents_store_is_found_in_code_only`). Exceptions (8 files over 2,000 production lines): `quick/panel.rs`, `store.rs`, `ui/automations.rs`, `ui/kit.rs`, `ui/mesh_sharing.rs`, `ui/session_view/tool_cards.rs`, `ui/session_view.rs`, `ui/settings.rs`; `model_picker.rs` (1,909) and `keys.rs` (1,504) are already under the budget once test bodies are excluded, so they need no exception. Local negative checks, reverted: a ceiling of 6,700 for `store.rs` (size 6,713) fails with "over its ceiling"; a ceiling of 7,714 (+501) fails with "more than 500 below its ceiling".
- [x] 2.4 Document the tool, the gate and the guardrails in `crates/querymt-gpui/knowledge/development.md` (new "Restructuring large modules" section). Verify the documented commands run as written and `cargo run -p querymt-agent --example repository_knowledge -- --root . check` passes.
  - Run: every documented command was run as written (`index`, `report`, `report --plan-skeleton`, `check`, the tool's nextest); `repository_knowledge -- --root . check` exits 0 after `acknowledge --whole-document --apply` of `development.md`, `README.md` and `ui.md` (their evidence was stale only because `#[expect]` lines were added to cited sources).

## 3. Spike: rust-analyzer moves over LSP

- [x] 3.1 Implement `move --plan` with the primary path of design D3:
  - Run: `cargo nextest run --manifest-path crates/querymt-gpui/tools/restructure/Cargo.toml`: 31 passed, including the three fixture tests. `moves_an_impl_block_into_a_child_module` also proves the result with `check` on fresh fixture indexes. Findings: rust-analyzer's `fix_visibility` handles fields (E0616, E0451) but offers nothing for method calls (E0624) or anything inside a macro call such as `println!`; there the tool puts `pub(crate)` (narrowed to `pub(super)`) at the definition rustc reports (`private method defined here`). Top-level moved items get their visibility bumped by the mover itself (`pub(super)`, or `pub(in super::super)` two levels down) and a re-export with the original visibility, so no E0603 is left for the assist. Plans gained an optional `source` (the module of the source file) so a test planned as `store/tests/a()` maps to `store/requests/tests/a()`.
  - resolve each planned symbol through SCIP to its `ra_ap_syntax` item node (docs, attributes and `#[cfg]` included);
  - cut the items into the new module file in source order, grouping methods into one `impl` block;
  - add the `mod` declaration, imports and `pub use` re-exports;
  - loop `cargo check` (host and wasm), applying rust-analyzer's `fix_visibility` assist over LSP at each private-access error and narrowing it to `pub(super)`;
  - run `cargo clippy --fix` (unused imports only) and `cargo fmt`.

  Verify on fixture crates in the tool's tests: `moves_an_impl_block_into_a_child_module`, `moves_non_contiguous_items_with_docs_and_cfg`, and `moved_type_private_fields_become_pub_super`.
- [x] 3.2 Run `move` on a throwaway branch for the `store/requests` plan (design D5). Verify the gate and `check` (host and wasm) pass, and that no doc comment, attribute or `#[cfg]` was left behind in `store.rs` (diff review). Also try rust-analyzer's `extract_module` on one contiguous run of free items and compare the result. Record in design.md D3 whether `extract_module` is used anywhere.
  - Run (throwaway `git worktree` of HEAD, `move --plan plans/store-requests.toml`, 44 items plus the `question` helper and the six request tests): moved 1,289 lines into `store/requests.rs` (`store.rs` 7,926 -> 6,637). In the worktree: `cargo check` host and wasm clean, `cargo nextest run -p querymt-gpui --bins` 1,725 passed / 9 skipped (the six request tests among them), `cargo fmt --check` and `cargo clippy --all-targets -D warnings` clean, `gpui-restructure check` equivalent on the host and the wasm index (and it fails with a plan that omits `PendingRequest#`). Diff review: every removed line of `store.rs` is in `requests.rs` apart from visibility bumps and re-wrapped signatures; no doc comment, attribute or `#[cfg]` was left behind. `extract_module`: not used, see design D3.

## 4. Split `src/store.rs` (move commits)

Each task: write or adjust the plan TOML under `openspec/changes/restructure-gpui-large-modules/plans/store-*.toml`, run `move`, run `check` (host and wasm) and the gate, then commit as a pure move and update the knowledge notes that name the moved code. Move PRs land as merge commits, never squashed (design D1). After the PR merges, add its move commits' hashes to `.git-blame-ignore-revs` in a follow-up commit. Reuse each step's "after" indexes as the next step's "before" indexes when `HEAD` and the tree are unchanged.

- [x] 4.1 Create the root `.git-blame-ignore-revs` (with a header comment explaining that it lists merged move commits and that `git blame -C -C -M` follows moved lines across files) and verify `git blame --ignore-revs-file .git-blame-ignore-revs crates/querymt-gpui/src/store.rs` runs.
  - Run: `git blame --ignore-revs-file .git-blame-ignore-revs crates/querymt-gpui/src/store.rs` runs.
- [ ] 4.2 Move plain data types and parsers into `src/store/types/{agent,model,session,mesh,provider}.rs`, with `pub use` re-exports in `store.rs`; verify `check` and the gate.
- [ ] 4.3 Move the request cluster into `src/store/requests.rs` and its tests (`question_parses_options_descriptions_and_custom`, `multi_select_answers_are_arrays_and_custom_is_wrapped`, `form_fields_keep_types_and_reject_unknown_ones`, `permission_keys_use_interaction_id_and_primary_allow`, `an_acceptance_asks_to_accept_its_result`, `recovery_only_over_secure_or_loopback`) alongside it; verify `check` and the gate with filter `test(/question|form_fields|permission_keys|acceptance|recovery/)`.
- [ ] 4.4 Move `AgentRuntime`, `OAuthFlow`, `ChildList` and `ConnState` into `src/store/runtime.rs`, making private fields that `store.rs` or sibling modules use `pub(super)` (design D6); verify `check` and the gate.
- [ ] 4.5 Move prefs into `src/store/prefs.rs`, and persistence and seeding (with `seed_tests`) into `src/store/persist.rs`; verify `check` and the gate with filter `test(/seed_tests|prefs|appearance|accent|usage_data/)`.
- [ ] 4.6 Move connection lifecycle into `src/store/connection.rs` (with `reconnect_backs_off_like_the_web_client` and `ext_answer_from_an_old_connection_is_ignored`); verify `check` and the gate.
- [ ] 4.7 Move models into `src/store/models.rs` (with the models and mode-model tests); verify `check` and the gate with filter `test(/model/)`.
- [ ] 4.8 Move the session catalog into `src/store/catalog.rs` and delegate references into `src/store/references.rs` (with `rendered_messages_share_exact_discovery`, `a_local_glance_is_reused_until_invalidated`, `an_older_agent_keeps_known_references_usable`, `owning_connection_wins_without_guessing_across_connections`); verify `check` and the gate.
- [ ] 4.9 Move the open-session hub into `src/store/hub.rs`, `AgentsStore::launch` into the existing `src/store/launch.rs`, invites into `src/store/invites.rs`, auth into `src/store/auth.rs`, and wire helpers into `src/store/wire.rs`; verify `check` and the gate (including `cargo nextest run -p querymt-gpui --bins -E 'test(/open_tests/)'`).
- [ ] 4.10 Move what remains of `store.rs`'s `mod tests` into `src/store/tests.rs`. Verify `store.rs` is under 500 lines, no new store module is over 1,100, and the `source_budget` exception for `src/store.rs` is removed.
- [ ] 4.11 Update `crates/querymt-gpui/knowledge/README.md` ("Top-level files", "Layers", "Where decisions are written down"), `agent-connection.md`, `sessions.md`, `mcp-servers.md`, `quick-panel.md` and `.qmt/knowledge.toml` for the new store files and their "design Dn" citations. Verify the repository knowledge check passes.

## 5. Break up `AgentsStore` (structural commits)

- [ ] 5.1 Introduce `requests::Requests` owning `Vec<PendingRequest>`, with GPUI-free operations (receive, resolve, trim, retire, reconcile, set draft); `AgentsStore` methods delegate and keep notify, save and RPC. Add plain `#[test]`s `resolved_requests_are_trimmed_to_the_cap`, `retire_marks_an_agents_requests_offline` and `reconcile_drops_elicitations_the_agent_no_longer_has`. Verify the gate with filter `test(/requests::/)` plus the existing request tests.
- [ ] 5.2 Move the pref setters (`note_pick`, `set_launch_mode`, `set_launch_reasoning`, workspaces, quick prefs, remote session peers) onto `Prefs`, with plain tests `a_pick_is_recorded_per_mode_and_recent` and `workspaces_are_unique_and_ordered`; verify the gate with filter `test(/prefs::/)` and the existing mode-model tests.
- [ ] 5.3 Move the delegate-reference lookup and glance-cache logic onto `DelegateReferences`, with plain `#[test]`s for cache invalidation. Move key/entity bookkeeping onto `OpenSessions`, whose tests for stale weak entries and re-keying use `TestAppContext` (it holds GPUI handles; design D7). Verify the gate with filter `test(/references::|hub::/)`.
- [ ] 5.4 Group `AgentRuntime` fields into `Connection`, `Catalog`, `ModelsState`, `MeshState` and `AuthState` (design D8). Rewrite reads with one `rust-analyzer ssr` rule per field, then fix struct literals, patterns and macro bodies from the `cargo check` errors. Make `rpc` store-private, and switch direct `capabilities` reads to the existing capability methods where one exists. Verify the gate, that `report` shows no external read of a store-only field, and that `rg -n 'rt\.rpc|\.rpc\b' crates/querymt-gpui/src/ui` finds no `AgentRuntime` access.
- [ ] 5.5 Make `AgentsStore.prefs`, `.configs`, `.launch` and `.requests` private, with getters plus `#[cfg(test)] prefs_mut()`/`configs_mut()`. Move `src/film/mod.rs` and inline tests to them (design D9). Verify the gate and that `rg -n '\.prefs\.\w+\s*=' crates/querymt-gpui/src --glob '!src/store*'` lists only test code.
- [ ] 5.6 Split `src/store/tests.rs` into per-module test files that are children of the code they test (`store/requests/tests.rs`, …). Verify the gate, and compare `cargo nextest list -p querymt-gpui --bins` against a listing saved before 4.2: every baseline test name (last path segment) is still present, and the only new names are the tests added in 5.1–5.3.
- [ ] 5.7 Update `knowledge/agent-connection.md` and `knowledge/README.md` for the sub-states and accessors; verify the repository knowledge check passes.

## 6. Split `src/ui/model_picker.rs`, `src/ui/keys.rs`, `src/ui/mesh_sharing.rs`

- [ ] 6.1 Move the inline tests of `model_picker.rs`, `keys.rs` and `mesh_sharing.rs` into `model_picker/tests.rs`, `keys/tests.rs` and `mesh_sharing/tests.rs` (one pure-move commit each, `check` plus the gate). Verify with `cargo nextest list` that the set of test names (last path segment) per file is unchanged.
- [ ] 6.2 Split `model_picker.rs` into `model_picker/{rows,search,card}.rs` per design D10 (plan, move, `check`, gate with filter `test(/model_picker/)`); verify no file in `ui/model_picker/` is over budget.
- [ ] 6.3 Move the command palette from `keys.rs` into `keys/palette.rs` per design D10 (plan, move, `check`, gate with filter `test(/keys::/)`).
- [ ] 6.4 Split `mesh_sharing.rs` into `mesh_sharing/{state,machines,providers,models_modal,quota}.rs` per design D10 (plan, move, `check`, gate with filter `test(/mesh_sharing/)`).
- [ ] 6.5 Extract the functions over 250 lines in these files (`QmtApp::provider_row`, `QmtApp::outgoing_editor`, `QmtApp::render_share_models_modal`) with `extract_function`, one region per commit, removing their `#[expect]`; verify `cargo cl-gpui` and the gate.
- [ ] 6.6 Remove the three files' `source_budget` exceptions and update `knowledge/ui.md` and `knowledge/README.md` for the new paths. Verify `source_budget` and the repository knowledge check pass.

## 7. Split `src/ui/session_view.rs`

- [ ] 7.1 Confirm `git status` shows no uncommitted edits to `src/ui/session_view*`, `session_pane.rs` or `turn_diff.rs`, and rebase onto current `main`. Verify the gate passes before any move.
- [ ] 7.2 Save a `cargo nextest list -p querymt-gpui --bins` baseline, then move the shared test rigs into `session_view/test_support.rs` (`#[cfg(test)]`; pure move, `check`, gate). Verify the frame-cost and golden tests (`transcript_frame_cost`, `compact_frame_cost_stays_within_comfortable`) still pass.
- [ ] 7.3 Move `RenderCtx` and `Density` into `render_ctx.rs`, and the transcript list machinery into `transcript.rs`, with their tests into `transcript/tests.rs` (design D10: tests are children of the module they test). Plan, move, `check`, gate with filter `test(/session_view::(render_ctx|transcript)|scroll/)`.
- [ ] 7.4 Move tool rendering into `tools.rs` and work/reasoning rendering into `work.rs`, each with its tests as a child `tests.rs`. Plan, move, `check`, gate with filter `test(/session_view::(tools|work)|reasoning/)`.
- [ ] 7.5 Move item rendering (messages, commands, compaction, failures, attachments, front matter) into `items.rs` with its tests into `items/tests.rs`. Plan, move, `check`, gate with filter `test(/session_view::items/)`.
- [ ] 7.6 Move `SessionPane` chrome methods into `chrome.rs`, composer methods into `composer.rs` and `render_session` into `body.rs`, each with its tests, and any tests still inline in `session_view.rs` into the matching module's `tests.rs`. Plan, move, `check`, gate with filter `test(/session_view/)`. Verify no `#[cfg(test)] mod` body is left in `session_view.rs`, and that the test names (last path segment) match the 7.2 baseline.
- [ ] 7.7 Split `SessionPane::session_chrome` by region with `extract_function` (one region per commit) until no function is over 250 lines, then remove its `#[expect]`. Verify the gate and an unchanged film render of a scene covering the session header and dock (`crates/querymt-gpui/film`).
- [ ] 7.8 Split `SessionPane::render_session` the same way, along with `render_tool` and `render_item` if they are still over 250 lines; verify the gate, `cargo cl-gpui` and an unchanged film render of a transcript scene.
- [ ] 7.9 Remove the `session_view.rs` `source_budget` exception and update `knowledge/ui.md`, `knowledge/sessions.md`, `knowledge/README.md` and module docs citing `src/ui/session_view.rs` (D6/D13/D15 of `add-quick-session-panel` and `attach-session-mcp-servers`). Verify the repository knowledge check passes.

## 8. Integration

- [ ] 8.1 Run `cargo nextest run --manifest-path crates/querymt-gpui/tools/restructure/Cargo.toml` and `gpui-restructure report`; verify the five target files are below budget, no function in them is over 250 lines, and `impl AgentsStore` appears only under `src/store*`.
- [ ] 8.2 Run the release web build `crates/querymt-gpui/web/build.sh --release` and verify `dist/querymt_gpui_bg.wasm` is produced (same as the CI web job). The `test-gpui.yml` dashboard-embed job covers `querymt-agent`, the only consumer of the crate (it embeds the wasm build); `cargo tree -i querymt-gpui` shows no Cargo dependents.
- [ ] 8.3 Run `cargo fmt -p querymt-gpui -- --check` and `cargo cl-gpui` on the final tree, and verify `openspec validate restructure-gpui-large-modules --strict` passes.

## Workflow follow-up

- Archive the change after review; the move plans under `plans/` stay with the archived change as the record of what moved where.
- After each move PR merges, add its move commits to `.git-blame-ignore-revs` (section 4 preamble).
- Follow-up changes: splitting the `QmtApp` and `SessionPane` entities, and the remaining crate-wide `too_many_lines` expectations.
