# Making a feature filmable

Read this when a scene step can't reach an element, or when the feature needs agent behaviour
the harness doesn't script yet. Keep every addition test-only (`#[cfg(test)]`), so production
rendering and behaviour don't change.

## Targets: make an element findable by id

The harness resolves `click`/`hover`/`scroll`/`mark` targets with `TestWindowExt::find`. Only
elements registered with `test_support()` are found:

- a plain `.id("x")` is **not** found;
- `debug_selector` is **not** found (its bounds are private to GPUI on a headless window);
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

**A kit component that isn't a div** (`kit::button(..)` is a gpui-kit `Button`, which never
registers itself): wrap it in a test-only div with its own id, and target the wrapper:

```rust
let ok = kit::button("mesh-confirm-ok").primary().label("Turn mesh on").on_click(..);
#[cfg(test)]
let ok = {
    use gpui_kit::test::TestSupportExt as _;
    div().id("mesh-confirm-ok-target").test_support().child(ok)
};
```

(`ui/agents.rs`, the mesh restart confirmation.) The click lands at the wrapper's centre,
which is the button.

**When `test_support()` changes the type** (it returns `Observed<..>`), a function's return type
no longer fits. Wrap the element at the call site with a small helper that is the identity
outside tests, rather than changing the function's signature:

```rust
#[cfg(test)]
fn findable(row: Stateful<Div>) -> impl IntoElement {
    use gpui_kit::test::TestSupportExt as _;
    row.test_support()
}
#[cfg(not(test))]
fn findable(row: Stateful<Div>) -> Stateful<Div> { row }
```

(`ui/mod.rs`, the sidebar's Mesh entry, id `Mesh`.)

**Last resort:** use a point target, `click = { at = [x, y] }` in logical window pixels. Measure it
from a still (stills are 2x). It breaks silently when the layout moves, so prefer ids.

## World: start in the right state

The world is built in `film/mod.rs` (`build_store`, `open`) from `WorldCfg` in
`film/scene.rs`. Already available:

- `session`, `sessions`, `models`, `agent_title`, `cwd`;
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
