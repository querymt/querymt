# Proposal

## Why

Five files in QueryMT Desktop (`crates/querymt-gpui`) have grown past 4,000 lines:
`src/ui/session_view.rs` (11,753), `src/store.rs` (7,926), `src/ui/model_picker.rs` (5,381),
`src/ui/mesh_sharing.rs` (4,271) and `src/ui/keys.rs` (4,173). Large files hurt because they
hide a larger problem. A rust-analyzer SCIP index of the crate shows:

- `AgentsStore` has 365 methods spread over `store.rs` and its child module files.
  `store.rs` holds only the biggest piece (123 methods, about 2,960 lines).
- UI code reads 43 of `AgentRuntime`'s ~65 fields and 36 `Prefs` fields directly.
- `QmtApp` has 303 methods over many `src/ui/*.rs` files.
- `SessionPane::render_session` (829 lines) and `SessionPane::session_chrome` (793) are single
  functions, and 22 functions in the crate are longer than 250 lines.
- Much of the size is inline tests: about 4,000 lines of `session_view.rs`, 3,470 of
  `model_picker.rs` (65%), 2,670 of `keys.rs` (64%), 1,000 of `mesh_sharing.rs` and 1,630 of
  `store.rs`.

Every in-flight desktop change edits these files. That makes reviews and merge conflicts
expensive and makes it hard to see where state is owned. A restructure done by hand-editing
text cannot be checked for behaviour preservation at this size, so this change also defines
how the moves are done and proven with Rust tooling (rust-analyzer, SCIP, clippy).

## What Changes

- **Tooling.** Add a small standalone Rust tool for this restructure, outside the
  workspace. It indexes the crate with `rust-analyzer scip`, reports clusters and coupling,
  moves items by their rust-analyzer syntax-tree ranges (`ra_ap_syntax`), applies
  rust-analyzer's `fix_visibility` assist over LSP for the visibility fix-ups, and checks
  that a move kept every symbol and reference (a SCIP equivalence diff). Long functions
  are split with rust-analyzer's `extract_function` assist.
- **Split `src/store.rs`** by the state each part owns, into `src/store/` modules: plain data
  types, requests (permissions and elicitations), the agent runtime, prefs, persistence and
  seeding, connection lifecycle, models, session catalog, delegate references, the
  open-session hub, invites and auth, and wire helpers. `store.rs` keeps the `AgentsStore`
  struct, its constructor, the module list and `pub use` re-exports, so `crate::store::X`
  paths keep working.
- **Break up the `AgentsStore` god object.** Move requests, prefs and persistence,
  delegate references and the open-session hub into owned sub-structs with their own
  logic and unit tests. Those tests need no `TestAppContext`, except for the open-session
  hub, which holds GPUI handles. Group `AgentRuntime` fields into sub-structs (connection,
  catalog, models, mesh, auth). The UI reads them through the sub-structs
  (`rt.catalog.sessions`). Fields only the store uses, including the RPC client, become
  private. `AgentsStore`'s writable `pub` fields become private, with getters.
- **Split `src/ui/session_view.rs`.** Move transcript rendering (rows, tool cards, reasoning,
  commands, compaction, failures) and `SessionPane` chrome and composer into
  `src/ui/session_view/` modules. Break `render_session` and `session_chrome` into named
  functions with `extract_function`.
- **Split `src/ui/model_picker.rs`, `src/ui/mesh_sharing.rs` and `src/ui/keys.rs`.** Move
  their inline test modules into `<name>/tests.rs`, then split the remaining code by concern
  (for example, the palette in `keys.rs` and quota editing in `mesh_sharing.rs`).
- **Guardrails.** Enable `clippy::too_many_lines` for the crate with a threshold; each
  remaining offender carries an `#[expect]` with a reason. Clippy has no file-length lint,
  so add a `source_budget` unit test in the bin target (it runs in `cargo t-gpui` locally
  and in CI) that fails when a production source file in `crates/querymt-gpui/src` grows
  past a line budget. Oversized files are listed as exceptions whose ceilings only go down.
- **Docs.** Update the repository knowledge notes (`crates/querymt-gpui/knowledge/*.md`,
  `.qmt/knowledge.toml`) and module docs so that paths and "design Dn" citations still point
  to the right code.

## Non-goals

- No user-visible behaviour, layout, keybinding, wire (ACP/JSON-RPC) or persisted state
  format change. The persisted desktop state file keeps its exact shape.
- No change to `QmtApp` or `SessionPane` entity state ownership. Their methods move between
  files and long functions are extracted, but splitting those entities into smaller entities
  is follow-up work.
- No split of other files under 4,000 lines (for example `quick/panel.rs`, `ui/md.rs`,
  `ui/settings.rs`), except where a guardrail exception has to name them. `quick/tests.rs`
  (4,856 lines, all tests) stays as is.
- No library target for the crate and no new workspace member. The restructure tool is
  excluded from the workspace and is not shipped.
- No custom Dylint lints. Module privacy and clippy cover the rules this change needs (see
  design).
- No changes to `querymt-agent-session-core` or other crates.

## Capabilities

### New Capabilities

None.

### Modified Capabilities

None. This is a pure restructure (`skip_specs: true` in `.openspec.yaml`): no requirement in
`openspec/specs/` changes.

## Impact

- **Packages:** `querymt-gpui` only (bin target; no feature flags change; both native and
  `wasm32-unknown-unknown` builds are affected because the moved code includes
  `#[cfg(target_family = "wasm")]` and `#[cfg(not(...))]` paths). No public Rust API outside
  the crate, config, hook, ACP, plugin, DB schema, Python or typeshare surface changes.
- **New dev-only tool:** a standalone Cargo package for the restructure tooling under
  `crates/querymt-gpui/tools/restructure/`, with its own empty `[workspace]` table so hakari
  and default builds ignore it. The root `Cargo.toml` does not change. It needs the
  `rust-analyzer` binary (rustup component; installed locally but not listed in
  `rust-toolchain.toml`, so plans record the version used) and reads indexes with the
  `scip` crate.
- **CI:** no workflow change. The `source_budget` test runs inside the existing
  `cargo t-gpui` job. The `clippy::too_many_lines` lint is enabled in
  `crates/querymt-gpui/Cargo.toml` `[lints]`, with a new `crates/querymt-gpui/clippy.toml`
  threshold, and runs in the existing clippy job.
- **In-flight work:** seven OpenSpec changes are in progress, and the working tree has
  uncommitted edits to `ui/session_view.rs`, `ui/session_pane.rs`, `ui/turn_diff.rs` and
  others. Each file split has to land as its own pure-move commit when no branch has
  pending edits to that file. Move PRs land as merge commits, not squashed. File budget
  exceptions get headroom so in-flight branches keep passing until their file is split.
- **Docs:** `crates/querymt-gpui/knowledge/{README,agent-connection,sessions,quick-panel,mcp-servers,development,ui}.md`,
  `.qmt/knowledge.toml`, and module docs that cite design decisions by file.
