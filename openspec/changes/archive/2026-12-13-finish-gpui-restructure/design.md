# Design

## Context

See proposal.md (Why) for the motivation. This change builds on
`restructure-gpui-large-modules` (cited below as "the earlier change"). Its design decisions
D1 (pure-move commits apart from structural ones), D8 (`AgentRuntime` field groups), D11
(split long functions by UI region) and D12 (guardrails) carry over unchanged.

The facts that shape the approach:

- **The 13 expectations** are listed in proposal.md. Each sits on a method of the entity
  that renders a page or dialog. `gpui_fixtures::all()` in `src/session/golden.rs` is the
  exception: it is a table of named golden scenarios, grouped by name prefix (`history:`,
  `commands:`, `compaction:`, `snapshot:`, `undo:`, `input:`). `clippy::too_many_lines` is
  `warn` with `too-many-lines-threshold = 250` (`crates/querymt-gpui/clippy.toml`), and
  `cargo cl-gpui` runs it with `-D warnings` over test code too.
- **`QmtApp`** (`src/ui/mod.rs` `QmtApp`) has 89 fields. Some already sit in page structs:
  `automations::AutomationPage`, `delegates::DelegateDialog`, `setup::SetupState`,
  `workspaces::WorkspacesPage`, `mesh_sharing::SharingPage`, `text_settings::TextUi`,
  `log_view::LogView` and `sidebar::SideUi`. About 55 are loose. A text search for
  `self.<field>` shows that most loose fields are used by one file:
  - `key_editing`, `provider_open`, `failed_plugins_open`, `general_advanced_open`,
    `templates*`, `appearance_scroll_open`, `key_input` and `quick_recording` only in
    `settings.rs`;
  - `d_name`, `d_command` and `d_address` only in `agents.rs`;
  - `join_input` and `join_seen` only in `mesh_join.rs`, and `mesh_details` only in
    `mesh.rs`;
  - `session_query`, `session_list`, `group_shown` and `session_children` only in
    `sessions.rs`;
  - `palette_mode` and `palette_highlight` only in `keys/palette.rs`, and
    `option_triggers` and `profile_viewport_h` only in `profile_select.rs`.

  The cross-file readers are `nav.rs`, `mod.rs` and a few tests. `nav.rs` reads them in
  `QmtApp::overlay_open` (a dozen `is_some()` checks) and in the route mapping
  (`settings_tab`, `session_filters`). Three fields are
  `#[cfg(not(target_family = "wasm"))]`: `confirm_mesh`, `quick_recording` and
  `quick_focus`.
- **`SessionPane`** (`src/ui/session_pane.rs` `SessionPane`) has 38 fields. Most are
  `pub(super)`, so all of `src/ui` can read and write them, and they are used by
  `session_view/{body,chrome,composer,items,tools,transcript}.rs`. The quick panel
  (`src/quick/panel.rs`) uses the pane through methods (`prompt_input`, `can_go_back`,
  `session`).
- **`gpui-restructure regroup --groups <toml>`**
  (`crates/querymt-gpui/tools/restructure/src/regroup.rs`) moves fields of one owner struct
  into sub-structs. It prefixes every field access that SCIP resolves to a moved field
  (host and wasm indexes, macro bodies included), then rewrites the struct. It was used for
  `AgentRuntime` (744 accesses in 67 files). It does not yet copy a field's attributes into
  the group struct, so a `#[cfg]` or doc comment on a moved field is lost.
- **Two measures of function length exist.** Clippy counts code lines only (no blank or
  comment lines). `gpui-restructure report` uses the SCIP enclosing range, which counts every
  line. The earlier change used both. Only clippy's runs in CI. By the SCIP range,
  `QmtApp::render_header` (258) and `QuickPanel::render_empty` (281) are over 250. By clippy's
  count they are 214 and 241, so they pass the lint.
- The earlier change's move commits are on the branch `restructure-gpui-large-modules`,
  which also carries this change and merges into `dev`, not `main`. `.git-blame-ignore-revs`
  exists but lists no hashes.

## Goals / Non-Goals

**Goals:**

- No `clippy::too_many_lines` expectation anywhere in `crates/querymt-gpui/src`. `cargo
  cl-gpui` passes at the current threshold, and a guard keeps exceptions from coming back.
  Clippy's count is the only length measure (D10).
- `QmtApp` and `SessionPane` hold their state in named sub-states, each owned by the page or
  region that uses it. Pure logic over those sub-states has plain `#[test]`s, with no
  `TestAppContext`.
- Every step is behaviour-preserving, checked by the same gate as the earlier change.

**Non-Goals:**

- Behaviour, layout or element-ID changes. New entities or `RenderOnce` components (D3).
- Changing how the earlier change's tool proves pure moves. This change has few pure moves:
  a regroup and an extraction are structural commits (earlier D1, part 2).

## Decisions

### D1. The reasons point at this change until the last expectation is gone

The first commit rewrites the 13 reasons to `"split pending: finish-gpui-restructure"`, and
`knowledge/development.md` changes with it ("A function that is still too long carries …").
This lands before the earlier change is archived, so no reason names an archived change.
Later commits only delete `#[expect]` attributes, never add one.

*Alternative:* a neutral reason with no change name. Rejected: the name is what tells a
reader the expectation is temporary and who removes it.

### D2. Long functions are split by region, after their sub-state exists

The method is the earlier change's D11. Each function is split by UI region (header, list,
rows, footer, dialog body, confirm strip) into methods that take `&self` or `&mut self`,
`window` and `cx` where needed, and return `impl IntoElement` or `AnyElement`. The work is
done by hand or with rust-analyzer's `extract_function` assist. The earlier change found the
assist rarely applies to builder chains with shared closures, so explicit parameters are
fine. Element IDs are string literals and move with their element. One function per commit,
checked by the gate.

Order: a function whose page gets a sub-state (D4) is split after that regroup. The regroup
is what removes most of the local `let x = self.a.b.clone()` preamble, and the region
methods can then take the sub-state (`&SettingsUi`) instead of the whole app. These
functions get the sub-state first:

- `settings_providers`, after `SettingsUi`;
- `render_start`, after `StartUi`;
- `render_sessions`, after `SessionsUi`;
- `render_join_dialog`, after `MeshUi`;
- `render_details`, `render_overlay` and `agent_row`, after `AgentsUi`;
- `QmtApp::new`, after all of them, because each group gets a `new(window, cx)` and the
  constructor shrinks to composing them.

`render_log_view`, `delegate_list`, `render_side_menu` and `RequestCards::request_card` read
state that already lives in a page struct (`LogView`, `DelegateDialog`, `SideUi`,
`RequestCards`), so they can be split at any time.

**Golden fixtures.** `gpui_fixtures::all()` is split by scenario prefix into `history()`,
`commands()`, `compaction()`, `snapshot()`, `undo()` and `input()`, each returning
`Vec<(&'static str, Batches)>`. `all()` chains them in the current order. The `tool`, `hev`
and similar closures that several groups share become private functions of the module.
Scenario names, their order and their batches stay byte-identical, so the golden outputs do
not change.

*Alternative for the fixtures:* a permanent `#[expect]` with a "data table" reason. Rejected:
the per-prefix split is mechanical, it keeps the "no exceptions" guard simple, and the groups
are easier to find than one 320-line literal.

### D3. Sub-states are plain structs inside the entity, not new entities

Each group of fields becomes a struct held by value in `QmtApp` or `SessionPane`, like
`SetupState` and `SideUi` today. Methods on a sub-state take `&self` or `&mut self` and
return values. They never take `Context`, spawn or notify. The entity method calls the
sub-state, then does the side effects (`cx.notify()`, store updates, focus). This is D7 of
the earlier change, applied to the UI entities.

Sub-states may hold GPUI handles (`Entity<InputState>`, `FocusHandle`, `ScrollHandle`)
because their pages need them. Their constructors then take `&mut Window` and
`&mut Context<QmtApp>` and only create those handles. Tests of logic that touches no handle
are plain `#[test]`s. Logic that needs a handle keeps `TestAppContext`, as the earlier
change's `OpenSessions` did.

*Alternative:* promote each page or region to its own `Entity<T>` with its own `Render`, or
make regions `RenderOnce` components. Rejected for this change:

- It changes which entity observes the store and when each part re-renders, so a store
  notification would reach the page through a different path.
- It changes where focus handles live and how `QmtApp::overlay_open` and the global
  shortcuts reach into a page.
- It changes element identity in the tree, because a child view is its own element.

Any of these can change behaviour (a missed re-render, a focus jump), and no test here would
prove otherwise. With plain structs, the element tree, the notify flow and focus stay exactly
as they are. A later change can promote a sub-state that turns out to be self-contained,
since the struct boundary is where it would be cut.

### D4. `QmtApp` groups

These groups come from the `self.<field>` survey. Each is a `[[group]]` in
`plans/qmt-app-groups.toml`, read by `regroup`.

| Struct (field) | Module | Fields |
|---|---|---|
| `SettingsUi` (`settings`) | `settings.rs` | `settings_tab`, `key_editing`, `provider_open`, `method_menu`, `theme_menu`, `failed_plugins_open`, `general_advanced_open`, `usage_data_info_open`, `general_danger_open`, `confirm_reset`, `templates`, `template_feedback`, `template_details`, `templates_help_open`, `appearance_scroll_open`, `key_input`, `oauth_code`, `quick_recording`†, `quick_focus`† |
| `PaletteUi` (`palette_ui`) | `keys/palette.rs` | `palette`, `palette_open`, `palette_mode`, `palette_highlight`, `palette_rows` |
| `StartUi` (`start`) | `start.rs` | `cwd`, `prompt`, `options_open`, `attachments`, `attach_error`, `launch`, `launch_task`, `workspace`, `pending_open` |
| `OptionSelect` (`start.select`, nested in `StartUi`) | `profile_select.rs` | `option_menu`, `profile_query`, `profile_cursor`, `profile_scroll`, `option_triggers`, `profile_viewport_h`, `profile_menu_bounds` |
| `AgentsUi` (`agents`) | `agents.rs` | `dialog`, `details`, `confirm_delete`, `d_name`, `d_command`, `d_address` |
| `MeshUi` (`mesh`) | `mesh.rs` | `invite_form`, `invite_agent`, `invite_ttl`, `join_input`, `join_seen`, `mesh_details`, `confirm_mesh`†, `mesh_action`, and `sharing` (already a `SharingPage`) |
| `SessionsUi` (`sessions`) | `sessions.rs` | `session_query`, `session_filters`, `session_groups`, `session_list`, `group_shown`, `session_children`, `confirm_session_delete` |

† `#[cfg(not(target_family = "wasm"))]`, kept on the field inside the group (D6).

`QmtApp` keeps the shell:

- the store, `page`, `nav` and `smooth_scroll`;
- the focus handles `app_focus` and `preview_focus`;
- the shared entities `pane`, `inbox_cards` and `model_picker`, with
  `model_picker_was_open`;
- the overlays and confirmations that do not belong to one page: `preview`, `fork`,
  `worktree`, `confirm_undo` and `copied`;
- `header_drag` and `header_press_claimed`;
- `last_escape`, `dismissed`, `_subs`, and the page structs that already exist.

The exact field lists are drafts. The plan is reviewed before the regroup, and a field can
move between groups then without changing this design (as in earlier D10). A field used by
the shell and by one page (for example `oauth_code` from `connectors.rs` and
`session_view/chrome.rs`) goes to the page group when the other readers are only reads.

`QmtApp::overlay_open` becomes the shell checks plus one `has_overlay()` per sub-state. Each
sub-state's `has_overlay()` and `close_overlays()` get plain tests, for example
`settings_reports_an_open_method_menu_only_on_its_page`.

*Field naming:* group fields are named for the page (`self.settings.tab`,
`self.sessions.filters`). Where a group name would repeat its member, the member drops the
prefix during the regroup (`settings_tab` → `settings.tab`). That is a rename on top of the
move, so `regroup` gets a `rename = { settings_tab = "tab" }` table per group (D6). The
alternative of keeping old names (`self.settings.settings_tab`) reads badly, and the earlier
change had to work around the same issue with `_state` suffixes.

### D5. `SessionPane` groups

`plans/session-pane-groups.toml`:

| Struct (field) | Fields |
|---|---|
| `ComposerState` (`composer`) | `prompt`, `rest_lines`, `max_lines`, `attachments`, `attach_error`, `options_open`, `delivery`, `slash_cursor`, `slash_dismissed`, `slash_scroll`, `blocked`, `oauth_code` |
| `ChromeState` (`chrome`) | `details_open`, `menu_open`, `plan_open`, `waiting_open`, `usage_totals`, `usage_pinned`, `usage_hovered` |
| `ItemsState` (`items`) | `expanded`, `copied`, `find`, `turn_diff`, `diff_cards`, `diff_cards_session` |

These stay on `SessionPane`: `store`, `density`, `glass`, `palette`, `session`, `back`,
`transcript`, `smooth_scroll`, `dismissed`, `cards`, `reserved_w`, `_session` and `_subs`.

The groups live in `session_pane.rs`, next to the struct. Their fields are `pub(super)`,
because the `session_view/` modules that read them are children of `ui`, the same audience
as today. Fields of `SessionPane` itself that no `session_view` module reads after the regroup
become private (`gpui-restructure report` decides, as in the earlier change's task 5.4).

The pure logic that moves onto a group gets plain tests:

- the slash-list cursor and dismissal on edit, from the `InputEvent::Change` subscription in
  `SessionPane::with_density`: `ComposerState::on_edit`;
- closing the header popovers: `ChromeState::close_all`;
- the edit-card viewer cache keyed by session: `ItemsState::retain_for_session`.

### D6. `regroup` carries attributes and renames

Two additions to `regroup.rs`:

1. When a field moves into a group struct, its outer attributes and doc comments
   (`#[cfg(..)]`, `///`) move with it. The `ra_ap_syntax` `RecordField` node range includes
   them, the same rule the mover uses for items. If a group holds a cfg-gated field, the
   group's initialiser in the owner's struct literal keeps the attribute on that field.
2. A `rename` table per group maps old field names to new member names, applied to the
   prefixed accesses (`self.settings_tab` → `self.settings.tab`) and to the struct
   definition.

Each addition gets a unit test on a fixture: `a_cfg_field_keeps_its_attribute_in_the_group`
and `a_renamed_member_is_rewritten_at_every_access`. Struct literals and patterns are still
fixed from compiler errors, as in the earlier change (13 were there).

### D7. Guard: no `too_many_lines` exceptions

`src/source_budget_tests.rs` gets a check: no file under `src/` contains `too_many_lines`
inside an `allow(..)` or `expect(..)` attribute. The test uses the existing
`blank_literals` scan, so a mention inside a string or comment does not count. It lands in
the commit that removes the last expectation. Until then the `expect`s ratchet down on their
own, because an unfulfilled `expect` fails `cargo cl-gpui`. `knowledge/development.md`'s
"The lint" paragraph then says to split a function rather than suppress the lint.

*Alternative:* `clippy::allow_attributes` with `#![deny]`. Rejected: it bans every `allow`,
not just this lint.

### D8. Closing out the earlier change

- **`.git-blame-ignore-revs`:** both changes sit on one branch that merges into `dev` as a
  merge commit (no squash, no rebase; a later `dev` to `main` merge must keep the commits
  too). Add the pure-move commits of `restructure-gpui-large-modules` (the commits its `tasks.md` records as "pure move", plus
  the test-file moves of 6.1, 7.3 to 7.6 and 7.2's rig move). Before adding each hash, verify
  it with `git merge-base --is-ancestor <hash> HEAD`, and again against `origin/dev` after
  the merge (git skips an unknown hash silently, so a rewritten hash would stop working
  unnoticed). Commits that mostly change the restructure tool are left out too. Structural commits (5.x regroups,
  extractions) are not listed: they change what a line says.
- **Caller paths (earlier D4):** `crate::store::X` re-exports stay the supported path. One
  pass with `rust-analyzer ssr` moves callers onto the module path only for re-exports used
  by three or fewer files outside `src/store*`, and drops those re-exports. Widely used
  names (`AgentConfig`, `SessionSummary`, `Model`, …) keep their re-export, because a rewrite
  across the UI would churn every in-flight branch for no reader benefit. `gpui-restructure
  report` provides the per-re-export reader counts.
- **Archive:** archive `restructure-gpui-large-modules` with `openspec-archive-change` on
  the same branch after D1 lands. Then repoint `knowledge/README.md` (the
  `restructure-gpui-large-modules` bullet that cites
  `openspec/changes/restructure-gpui-large-modules/design.md`) and any other citation of
  that path to the archive directory.

### D9. Order

```mermaid
flowchart LR
  A[D1 reasons<br/>retargeted] --> B[archive earlier change<br/>blame revs]
  A --> C[regroup tool<br/>D6]
  C --> D[QmtApp regroups<br/>one group per commit]
  D --> E[split that page's<br/>long functions]
  A --> F[split functions on<br/>existing page structs<br/>and golden fixtures]
  C --> G[SessionPane regroup]
  E --> H[QmtApp::new<br/>last]
  F --> H
  G --> H
  H --> I[D7 guard<br/>docs, report]
  B --> J[caller paths<br/>optional pass]
```

Each regroup is one structural commit. It is prepared against current `main` right before
it merges, because it touches many files: the plan is by symbol, so it is regenerated in
minutes.

### D10. One length measure, clippy's, and the threshold stays at 250

Function length is measured only by clippy's `too_many_lines`, the count of code lines that
CI enforces. The SCIP-range figures of `gpui-restructure report` are for analysis only. They
are not a target, and no task splits a function that passes the lint.
`QmtApp::render_header` and `QuickPanel::render_empty` are therefore out of scope.

The threshold stays at 250. A clippy run with the threshold lowered to 60 (a throwaway
`CLIPPY_CONF_DIR`, native target, `--all-targets`) shows how the crate's roughly 6,200
functions are spread. Functions carrying an `#[expect]` are hidden from that run, so the 13
are counted from the earlier change's report.

| Code lines | Functions |
|---|---|
| 61–100 | 151 |
| 101–150 | 66 |
| 151–200 | 41 |
| 201–250 | 9 |
| over 250 | 13 (the `#[expect]`s) |

- **Raising the threshold** (to 300 or 400) would excuse about half of the 13 at 300 and
  about 10 at 400. The longest functions would still fail: `settings_providers` is about 620
  code lines, `render_start` about 440 and `render_sessions` about 410. These are the
  functions the sub-state work (D4) restructures anyway, so a higher threshold saves little
  work. It would also let every future function grow to that size. The distribution has no
  natural cut-off above 250 that a new threshold could follow.
- **Lowering to clippy's default of 100** would flag about 130 functions. Most are GPUI
  element-builder chains, which read worse when split that finely.
- **Lowering to 200 later** is cheap. Once this change has landed, it adds 9 functions:
  - `QuickPanel::render_empty` (241)
  - `QmtApp::settings_profiles` (219)
  - `QmtApp::render_header` (214)
  - `AgentsStore::launch` (212)
  - `render_mesh` (211)
  - `provider_row` (211)
  - `render_delegate_dialog` (209)
  - `field_block` (204)
  - `quota_line` (203)

  It is left out of this change, which keeps the constants (proposal Non-goals). It is
  recorded as a possible follow-up ratchet.

## Risks / Trade-offs

- [A regroup misses an access inside a macro or a `#[cfg(wasm)]` path] → `regroup` reads
  host and wasm indexes and rewrites macro bodies. The wasm `cargo check` is part of the
  gate.
- [Struct literals of `QmtApp` in tests and the film harness (`src/film/mod.rs`) need
  hand edits] → The compiler lists them. Nested literals with the group's `Default` where
  one exists, as in the earlier change's task 5.4.
- [Borrow conflicts after grouping: a method borrows `self.settings` mutably while a
  closure reads `self.store`] → These are disjoint field borrows, which Rust allows. A
  conflict only appears where code goes through `&mut self` methods, and there the compiler
  error points at the line to restructure.
- [Region extraction changes closure captures, and so behaviour] → Element IDs are string
  literals and stay. The gate includes the UI tests that click through each page, and a film
  render where a scene covers the page (`crates/querymt-gpui/film/scenes`, compared by md5
  as in the earlier change's 7.7).
- [The regroup conflicts with in-flight branches] → One group per commit, regenerated
  against `main` right before merging. Branches rebase by re-applying their hunks with the
  new prefix, and the prefix is mechanical.
- [The renames in D4 make `git blame` noisier than a pure prefix] → Accepted. Regroups are
  structural commits and stay out of `.git-blame-ignore-revs` either way.

## Migration Plan

No runtime migration: no persisted state, wire or config shape changes. Each commit is
independently revertible. A reverted regroup leaves the field flat again, and later
extractions on that page would need to be reverted first.
