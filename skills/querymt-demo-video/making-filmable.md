# Making a feature filmable

Read this when a scene step can't reach an element, or when the feature needs agent behaviour
the harness doesn't script yet. Keep every addition test-only (`#[cfg(test)]`) or inert (a
`test_support()` call, an accessible name), so production rendering and behaviour don't change.

## Targets: make an element findable

The harness resolves `click`/`hover`/`scroll`/`mark` targets in one of two ways, both through
elements that report themselves to `gpui_kit::test`:

- **An element id** (`click = "composer-input"`), with `TestWindowExt::find`. The element needs
  an id and `.test_support()`.
- **A driver selector** (`click = 'role:listboxoption label:docs'`), with the Kit driver's
  `Session` (the same finder as the running app's `GPUI_KIT_DRIVER`; try the selector there
  with `find ...` first). Terms: `id:`, `label:`, `role:`, `within=<id>`, `nth=<n>`. A string
  that starts with `id:`, `label:` or `role:` is a selector; any other is an element id. Quote
  a label with spaces (`'label:"Search models"'`, a TOML literal string keeps the quotes). The
  one match, else the one visible match, is used; otherwise the film stops and lists the paths.

Prefer a selector for **rows and fields whose id is generated or composite** (a list of models, of
servers): give the row `.test_support()`, a role and an accessible name, instead of an extra
overlay element. That is also what a screen reader needs, so it is not test-only code:

```rust
row.id(kit::keyed("model-row", key))
    .test_support()
    .role(Role::ListBoxOption)
    .aria_label(model.label.clone())
```

(`ui/model_picker/rows.rs`, `ui/mcp_servers.rs`.) A Kit `Input` takes `.aria_label("Search
models")` (`ui/model_picker/search.rs`). Do not add a wrapper or an overlay div for a test:
it ships in the release build.

What is not found:

- a plain `.id("x")` is **not** found, and `debug_selector` is **not** found (its bounds are
  private to GPUI on a headless window);
- `test_support()` does nothing without the kit's `test-support` feature, which is on in
  test builds.

**A `Div` or `Stateful<Div>`** you build yourself:

```rust
let button = kit::accent_btn("mesh-enable", enabled, true, p);
#[cfg(test)]
let button = {
    use gpui_kit::test::TestSupportExt as _;
    button.test_support()
};
```

(`ui/mesh.rs`, the `mesh-enable` / `mesh-disable` buttons.)

**A kit component** (`kit::button(..)` is a gpui-kit `Button`) registers itself under the id you
gave it, so `click = "mesh-confirm-ok"` works with no change. It has no `.test_support()` call:
do not wrap it (`a_kit_button_is_found_by_its_own_id` pins this).

**When `test_support()` changes the type** (it returns `Observed<..>`), a function's return type
no longer fits. Return `AnyElement` (`.into_any_element()`), or wrap the element at the call
site with a small helper that is the identity outside tests:

```rust
#[cfg(test)]
fn findable(row: Stateful<Div>) -> impl IntoElement {
    use gpui_kit::test::TestSupportExt as _;
    row.test_support()
}
#[cfg(not(test))]
fn findable(row: Stateful<Div>) -> Stateful<Div> { row }
```

(`ui/mesh.rs`, the mesh entries; `ui/mod.rs`, the sidebar's Mesh entry, id `Mesh`.)

**Last resort:** use a point target, `click = { at = [x, y] }` in logical window pixels. Measure it
from a still (stills are 2x). It breaks silently when the layout moves, so prefer ids and selectors.

## World: start in the right state

The world is built in `film/mod.rs` (`build_store`, `open`) from `WorldCfg` in
`film/scene.rs`. Already available:

- `session`, `sessions`, `models`, `agent_title`, `cwd`;
- on a listed session, `appears`, `done`, `archived` (seconds of the clip) and `node = { id, label }`:
  sessions another client starts, on this machine or a mesh peer, that finish and are archived
  (`film/sessions.rs`; the app learns of them from the agent's `session/list`, as with a real agent);
- `page = "start" | "sessions" | "agents" | "mesh" | "settings"`, through
  `QmtApp::show_page_for_test`;
- `process = "qmtcode --acp"` plus `[world.mesh]`: the agent is the bundled local `qmtcode`
  with mesh off, and a restart reaches a scripted process.

To add a world option:

1. Add the field to `WorldCfg`, or a nested `#[serde(deny_unknown_fields)]` struct, with
   doc comments.
2. Validate it in `resolve()`, with an error that names the key.
3. Apply it in `build_store`/`open` through store or app hooks that are `#[cfg(test)]`
   (`runtime_mut_for_test`, `*_for_test` methods). Prefer an existing test helper from the
   feature's own UI tests. They usually build exactly this state.
4. Add a unit test in `scene.rs` (its parse and validation), and document the option in
   `crates/querymt-gpui/knowledge/development.md`.

## Agent: script what the app asks

In a fixture world, `film/agent.rs` `FakeAgent::answer` handles the app's requests every frame:
`session/new`, a held `session/prompt` (released by `end_turn`), and `{}` for everything else.
Scene steps (`stream`, `tool_call`, `state`, `notify`, `end_turn`) push notifications.

- **The feature reads a request result** (a list, status or capabilities): answer that method
  in `FakeAgent::answer`, fed from scene data. Add a unit test with the request and its
  expected wire shape.
- **A list changes over time** (sessions that start and finish): put the times in the scene data and
  answer the request from the data at the film's clock, as `film/sessions.rs` does for `session/list`.
  Test the answer through the app's own parser (`SessionSummary::from_list_entry`), so the harness
  and the app cannot drift apart: that test found `runtimeStatus` in the wrong place.
- **The feature pushes server notifications:** a `notify` step with the raw JSON-RPC
  `{ method, params }` is often enough, with no code change.
- **The feature restarts or reconnects the agent:** the app calls `transport::connect`. In test
  builds, that first asks `transport::fake` (a thread-local connector). The harness installs
  a connector for `world.process` that hands back a channel pair (`film::Spawned`), answered by
  `agent::process_answer`. It holds its answers for `restart_delay` seconds, so the
  "restarting" state stays on screen. Reuse this for any feature that starts a process. Never
  let a scene start a real `qmtcode`.

## Composition: add a presentation feature

The template is `demos/shared/app-clip.html`. It reads the timing file
(`target/film/<clip>/<clip>.film.json`): `events` (with `kind`, `t`, `pct`, `until` and flags
like `no_zoom`), `marks`, `captions`. To add a directing control:

1. Add the scene key (`RawStep`/`Step` in `film/scene.rs`, with validation and a test).
2. Write it into the event (`film/timing.rs` `Event`, set in `film/mod.rs` where events are
   built). Omit it when it's at its default value (`skip_serializing_if`).
3. Read it in the template. Zoom logic lives between `/* zoomPlan:start */` and
   `/* zoomPlan:end */` and is unit-tested by `demos/build.test.mjs`, so add a test there.
4. With GSAP `fromTo` on a timeline, pass `immediateRender: false`. Otherwise its *from* state
   is painted at time 0, so the clip opens zoomed.
5. Re-render every clip (`demos/film.sh --no-film --all`) and look at them. The template is
   shared.

A control that only the composition needs (it draws something, the app does nothing) can be a `mark`
name instead of a scene key: `markKind` in the template reads the name (`cam@`, `call:`, `spot:`,
`show:`), the harness records it as it is, and no Rust changes. Add the name to `markKind`, which is in
the tested block, and a test. A label in `data-composition-variables` must not hold an apostrophe: the
attribute is single-quoted, and the lint fails on the cut-off JSON.
