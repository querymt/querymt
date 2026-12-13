# Proposal

## Why

`restructure-gpui-large-modules` split the five largest files of QueryMT Desktop
(`crates/querymt-gpui`) and is complete, but it deliberately left work for a follow-up (its
design D11, proposal Non-goals, and the "Workflow follow-up" section of its tasks), and
nothing picks that work up yet:

- 13 functions still carry
  `#[expect(clippy::too_many_lines, reason = "split pending: restructure-gpui-large-modules")]`.
  The reason names a change that will not split them and is about to be archived, so it is
  misleading as it stands.
- `QmtApp` (89 fields, `impl QmtApp` blocks in 33 files) and `SessionPane` (38 fields, most
  `pub(super)` and written from the `session_view/` modules) are still flat state bags.
  Splitting their state by owner was named as follow-up work.
- The move commits are not yet in `.git-blame-ignore-revs` (that has to wait for their pull
  request to merge), and the optional rewrite of callers onto the new `store::*` paths (D4 of
  that change) was not done.

The function splits and the state split are the same job. Most of the long functions are
long because they read and write a dozen loose fields of the entity. Once the fields belong to
page-sized sub-states, the functions split along the same lines.

## What Changes

- **Honest reasons now.** The 13 `#[expect]`s say `split pending: finish-gpui-restructure`
  until each one is removed, and `knowledge/development.md` says so too. This lands before
  `restructure-gpui-large-modules` is archived.
- **Split the remaining long functions.** These are `QmtApp::settings_providers`,
  `render_start`, `render_sessions`, `render_join_dialog`, `render_details`, `render_overlay`,
  `agent_row`, `render_log_view`, `delegate_list`, `render_side_menu` and `QmtApp::new`,
  plus `RequestCards::request_card` and the golden fixture table `gpui_fixtures::all()`.
  Each is split by UI region (or by scenario for the fixtures) into named functions, the
  same way `SessionPane::render_session` was. Each `#[expect]` is removed when its function
  is split. At the end the crate has no `too_many_lines` expectation, and the
  `source_budget` test fails if one is added. Function length is measured one way only:
  clippy's count of code lines, against the current threshold of 250 (design D10).
- **Split `QmtApp`'s state by owner.** The loose fields are grouped into plain sub-state
  structs, one per page or dialog that owns them: Settings, the command palette, the start
  composer and its option selects, the Agents page and dialog, the Mesh page dialogs, and the
  Sessions page. `QmtApp` keeps the shell: store, page, navigation, focus, the shared pane and
  overlays. The pure logic (resets, "is an overlay open", filters) moves onto the sub-states,
  with plain `#[test]`s. `QmtApp::new` builds each sub-state with that sub-state's own
  constructor.
- **Split `SessionPane`'s state the same way.** The composer, chrome (header popovers and
  usage) and transcript item state become sub-structs. The `session_view/` modules read them
  through those structs, and fields that only `session_pane.rs` uses become private.
- **Tool support.** `gpui-restructure regroup` learns to carry `#[cfg(..)]` and doc
  attributes of grouped fields (three `QmtApp` fields are native-only).
- **Close out the earlier change.** Record its merged move commits in
  `.git-blame-ignore-revs`. Rewrite callers of `crate::store::X` re-exports onto the new
  module paths where that removes a re-export (D4). Archive `restructure-gpui-large-modules`
  and repoint the knowledge notes that cite its path.

## Non-goals

- No user-visible behaviour, layout, keybinding, wire (ACP/JSON-RPC) or persisted state
  change.
- No new GPUI entities and no `RenderOnce` components. Sub-states are plain fields of the
  existing `QmtApp` and `SessionPane` entities, so notify, focus and element identity stay
  exactly as they are (design D3 explains why). Promoting a sub-state to its own entity is a
  behaviour-bearing change and would get its own proposal.
- No split of files still in the `source_budget` exceptions table (`quick/panel.rs`,
  `ui/automations.rs`, `ui/kit.rs`, `ui/session_view/tool_cards.rs`, `ui/settings.rs`)
  beyond what the function splits move. Their ceilings follow the ratchet down.
- No change to `AgentsStore` or `AgentRuntime` structure (done in the earlier change), and
  no new methods for the two direct `capabilities` reads that change left in place.
- No change to the budget constants (2,000 lines per file, 250 per function, 500 of
  headroom). Design D10 records why 250 stays, and that lowering it to 200 is a possible
  later ratchet.
- No changes outside `crates/querymt-gpui`, apart from `.git-blame-ignore-revs`, the
  archived change directory and `.qmt/knowledge.toml` paths.

## Capabilities

### New Capabilities

None.

### Modified Capabilities

None. This is a pure restructure (`skip_specs: true` in `.openspec.yaml`), and no
requirement in `openspec/specs/` changes.

## Impact

- **Packages:** `querymt-gpui` only (bin target). Both the native and the
  `wasm32-unknown-unknown` builds are affected, because `QmtApp` has
  `#[cfg(not(target_family = "wasm"))]` fields and the quick panel is native-only. No
  feature flags change. Nothing changes in the public Rust API, config, hooks, middleware,
  ACP or provider wire shapes, the Extism contract, the session DB, Python bindings or
  typeshare types.
- **Dev tool:** `crates/querymt-gpui/tools/restructure` (`regroup`: field attributes). The
  tool is outside the workspace and not shipped.
- **Tests and guardrails:** new plain unit tests for the sub-states, and one more check in
  `src/source_budget_tests.rs`: no `clippy::too_many_lines` allow or expect under `src/`.
  The existing UI, film and golden tests are the regression suite.
- **CI:** no workflow change.
- **In-flight work:** the state split rewrites field accesses across `src/ui/` (as the
  `AgentRuntime` regroup did across 67 files), so each regroup lands as its own commit,
  prepared against current `main` right before it merges.
- **Docs:** `crates/querymt-gpui/knowledge/{README,development,ui,sessions,quick-panel}.md`,
  `.qmt/knowledge.toml` paths, and module docs that cite the archived change.
