# Design

## Context

See proposal.md for why. All paths below are relative to `crates/querymt-gpui` unless they start with `.` or `crates/`.

What the code does today, and what 1.0 changes under it:

- `Cargo.toml` depends on `gpui-kit = "0.12.0"` with `default-features = false` and the features `gpui-pre`, `component`, `assets`, `x11`, `syntect` (dev: `test-support` instead of `syntect`). In 1.0 the `gpui-pre` feature keeps its name and selects the official `gpui`, `gpui_platform`, `gpui_platform_apple` and `gpui_platform_web` crates, all pinned `=0.3.0`. `web-threads` stays off, so the web build still needs no nightly feature.
- Two direct dependencies exist only to reach into the GPUI that Kit builds: `gpui-pre = "=0.3.15"` (optional, feature `hot-patch`, switches on GPUI's `hot-reload`) and `gpui-pre-apple = "=0.3.15"` (macOS dev-dependency, `gpui_apple::AppleTextSystem` in `src/film/mod.rs` `open`).
- GPUI's `App::open_window` and `gpui_kit::open_window` are asynchronous since Kit 0.13: they return `Task<Result<..>>`, the builder closure must be `'static`, and dropping the task before it finishes cancels the window. `TestAppContext::add_window` and `TestAppContext::open_window` stay synchronous.
- Windows are opened in four production places, all written as synchronous calls that return the window:
  - `src/ui/mod.rs` `open_main_window`, called from `src/main.rs` `run` (wasm and native branches) and from `src/quick/mod.rs` `QuickHost::show_main` and `QuickHost::open_in_main`;
  - `src/quick/panel.rs` `open_window`, a loop over `window_kinds` that calls the raw `cx.open_window` (not Kit's, see the comment there) and returns the first kind that opens; called from `QuickHost::show`.
- `QuickState::resume` (`src/quick/mod.rs`) takes the session, draft and picks out of the state when a panel is opened; they come back through `QuickPanelEvent::Closed` in `QuickHost::on_panel_event`.
- About 50 test call sites in 31 files call `gpui_kit::open_window(..).unwrap()` on a `TestAppContext`, most of them inside a `cx.update(|cx| { .. })` closure that also builds the store. `src/quick/tests.rs` `rig` and `src/film/mod.rs` `open` call the production `open_main_window` / `gpui_kit::open_window`.
- `WindowExt::open_dialog` and `open_alert_dialog` return a `DialogId` since 0.13 (10 call sites in `src/ui/mcp_servers.rs`, `src/ui/session_tools.rs`, `src/ui/session_titles.rs`).
- `.test_support()` makes an element findable by its id. It is a no-op without Kit's `test-support` feature, which today is on only in test builds. Kit's `driver` feature turns it on in a normal build. Fifteen elements carry it; three local `findable` helpers (`src/ui/mod.rs`, `src/ui/mesh.rs`) are `#[cfg(test)]`.

Checked against the 1.0 sources, so not open: the feature names, the stable wasm build at the manifest level, `HeadlessAppContext::with_platform(text_system, assets, platform::current_headless_renderer)` (Kit's own `crates/kit/tests/rendering.rs` uses exactly this), `hot-reload` on `gpui` 0.3.0, and that `gpui_kit::driver` has one public item, `deny_input`.

## Goals / Non-Goals

**Goals:**

- One change, one lockfile move: `gpui-kit` 1.0 for native, wasm and tests.
- Asynchronous window opening that keeps today's user-visible behaviour and adds the guarantees in `specs/desktop-windows`.
- A drivable debug build with no driver code in shipped builds (`specs/desktop-ui-driver`).
- Test changes that are mechanical and do not change what any existing test waits for.

**Non-Goals:**

- Any new Kit component or API beyond what compiling against 1.0 requires and the driver ids.
- Changing how the quick panel builds its root (it keeps the raw `cx.open_window` and its transparent `Root`).
- Changing any theme file, key binding or preference.

## Decisions

### D1. One hop, same feature list

Bump both `gpui-kit` entries to `"1.0"` and keep `default-features = false` and the feature lists as they are. Add `driver = ["gpui-kit/driver"]` under `[features]`.

Alternative: stop at 0.13 first (still `gpui-pre`) so API breaks and the backend swap can be told apart. Rejected by the user: one lockfile move and one manual pass. The cost is that a regression cannot be attributed to a hop; D9 lists the checks that stand in for that.

### D2. Direct GPUI dependencies follow Kit's pins

- `hot-patch`: replace `gpui-pre` with `gpui = { version = "=0.3.0", optional = true, features = ["hot-reload"] }` in the non-wasm dependency table, and `hot-patch = ["dep:gpui"]`. Crate-local, not a workspace dependency, as today. No source names the crate; it only unifies the feature into the GPUI Kit builds. `src/` must keep importing GPUI through `gpui_kit` only.
- Film harness: replace `gpui-pre-apple` with `gpui_apple = { package = "gpui_platform_apple", version = "=0.3.0", features = ["font-kit"] }` in the macOS dev-dependency table. The rename keeps `gpui_apple::AppleTextSystem` in `src/film/mod.rs` as written, and it is the key Kit itself uses for this crate. `font-kit` is what Kit's `gpui_platform` enables; the text system is behind it.
- `scripts/hot-patch.sh` `DX_VERSION` must equal the `subsecond` version `gpui` 0.3.0 resolves to in `Cargo.lock`. Read it from the lockfile after the bump and change the script and `knowledge/development.md` only if it is no longer 0.7.10.

`querymt-gpui` is not in the workspace-hack (`.config/hakari.toml` `traversal-excludes`), and no provider crate depends on it, so the wasm32-wasip1 provider builds are unaffected. Python and mobile-ffi do not depend on it either.

Fallback if `gpui_platform_apple` 0.3.0 does not export `AppleTextSystem` publicly: use `gpui_kit::platform::current_platform(true).text_system()` on macOS as on Linux and run the film tests on the main thread (a `harness = false` test target, as Kit's rendering test does). This is only taken if the first build fails, and would be recorded as a deviation.

### D3. `open_main_window` returns the task; startup awaits it

`src/ui/mod.rs` `open_main_window` returns `Task<Result<(AnyWindowHandle, Entity<QmtApp>)>>`, which is what `gpui_kit::open_window` returns. Its builder already owns a clone of the store, so it is `'static`.

`src/main.rs` `run`:

- wasm: spawn a task that awaits the window, then `cx.activate(true)`. On error, panic with the error (the browser console shows it), as the `expect` does today.
- native, with a main window: spawn one task that awaits the window, then runs today's sequence in the same order: `cx.activate(true)`, `QuickHost::install(store, Some(main), cx)`.
- native, `--quick`: unchanged and synchronous: `QuickHost::install(store, None, cx)`, then `host.show(cx)`.

The native branch moves into a function of its own (`open_at_startup(store, panel_only, cx)` in `src/main.rs`), so a test can call it on a `TestAppContext`; `run` only calls it. The text of the startup error comes from a small function (`startup_failure`) that a test can call, because the test platform cannot be made to refuse a window.

On a startup error on native, the task prints the error to stderr, runs what `on_app_quit` runs for local agents (`agent_lifetime::kill_all`), and calls `std::process::exit(1)`. A panic inside a spawned foreground task is not a dependable way to end the process with a status, and `cx.quit()` exits 0.

Alternative: install `QuickHost` before the window resolves and hand it the window later. Rejected: the hotkey and tray would be live while `main` is unknown, which is exactly the double-open case D4 has to handle, at startup for no gain.

### D4. Main-window requests are queued while it opens

`QuickHost` gains two fields:

- `opening_main: Option<Task<()>>`, the pending reopen;
- `after_main: Vec<MainRequest>`, what to do once the window is open, where `MainRequest` is a boxed `FnOnce(&mut QuickHost, AnyWindowHandle, Entity<QmtApp>, &mut Context<QuickHost>)`.

One method, `with_main(request, cx)`, replaces the two `match self.live_main(cx) { .. None => open_main_window(..) }` blocks:

- window live: run `request` now;
- otherwise push `request`; if `opening_main` is `None`, call `open_main_window` and store a task that awaits it and then calls `main_opened(result, cx)`.

`main_opened` clears `opening_main`; on `Ok` it sets `self.main` and runs the queued requests in order; on `Err` it logs today's warning (`could not reopen the main window`) and drops the queue.

`show_main` becomes `with_main(activate with the token)`, `open_in_main` becomes `with_main(show session, apply the pane event, activate, close the handed-off panel)`. `open_link` is unchanged: it calls `show_main` and then tells the store to open the Join dialog, which does not need the window.

```mermaid
stateDiagram-v2
    [*] --> Closed
    Closed --> Opening: request / queue it, start open
    Opening --> Opening: request / queue it
    Opening --> Open: opened / run queue in order
    Opening --> Closed: failed / warn, drop queue
    Open --> Open: request / run now
    Open --> Closed: user closes the window
```

Alternative: a shared future every caller awaits. Rejected: callers are `&mut self` methods on the host; a queue keeps the order explicit and needs no cloning of tasks.

### D5. The panel opens through a cancellable task; cancelling returns its session

`src/quick/panel.rs` `open_window` returns `Task<Result<(AnyWindowHandle, Entity<QuickPanel>)>>`:

- The fallback over `window_kinds` moves into a small generic async helper, `first_to_open(kinds, open)`, which awaits `open(kind)` for each kind in order and returns the first `Ok` or the last error. It knows nothing about windows, so a test drives it with a fake opener.
- Opening one kind stays the raw `cx.open_window` with the transparent `Root`. Its builder is `'static`: it owns clones of the store and the `Resume`, and hands the built `Entity<QuickPanel>` out through an `Rc<RefCell<Option<_>>>`, the same way `gpui_kit::open_window` does.

`QuickHost` gains `opening_panel: Option<PanelOpening>`, holding the task and a clone of the `Resume` (it is `Clone`):

- `show`: panel open → activate it (today's behaviour); `opening_panel` set → return; otherwise take the `Resume`, start the open, store both. When the task resolves: `Ok` → today's code (activate, subscribe, set `self.panel`); `Err` → today's warning, and return the `Resume` to the state.
- `hide`: `opening_panel` set → drop the task, which cancels the window, and return the `Resume` to the state; otherwise today's dismissal.
- `toggle`: panel open or opening → `hide`, else `show`.

Returning the `Resume` uses the path `QuickPanelEvent::Closed` already uses (`QuickState::hide` with the session and draft, then the picks, then the release timer), so a cancelled or failed opening is the same as a panel that closed at once. This also fixes a loss that exists today: a failed open drops the taken session and draft.

```mermaid
sequenceDiagram
    participant U as Shortcut
    participant H as QuickHost
    participant G as GPUI
    U->>H: toggle
    H->>H: take Resume, keep a clone
    H->>G: open panel window (task)
    U->>H: toggle (window not yet open)
    H->>G: drop task (cancel)
    H->>H: return Resume to state
    Note over H: no panel; next toggle opens with the same session and draft
```

Alternative: ignore every request while the panel opens. Rejected: a quick double press would leave the panel open, where today it ends closed.

### D6. Tests open windows synchronously through one helper

Add a test-only module, `src/ui/test_window.rs` (`#[cfg(test)]`), with:

- `open(cx: &mut TestAppContext, size: Option<Size<Pixels>>, build) -> (AnyWindowHandle, Entity<V>)`: opens with `TestAppContext::open_window(size, ..)` or `add_window(..)` and wraps the view in `gpui_kit::base::Root`. This is Kit's own fixture (`crates/kit/tests/common/mod.rs` at v1.0.0), which exists because fixtures borrow test locals and must not wait a turn of the loop.
- `ready(task)`: returns the output of a task that has already finished, panicking otherwise (also from Kit's fixture).

The ~50 test sites change from `cx.update(|cx| { setup; gpui_kit::open_window(..).unwrap() })` to the setup in `cx.update` followed by `test_window::open`. Because the helper is synchronous and runs no executor, no existing test sees tasks run earlier than before. The two sites that pass explicit bounds (`src/ui/settings.rs`, `src/ui/setup.rs` tests) pass the size.

Tests that go through production code keep doing so: `src/quick/tests.rs` `rig` calls `open_main_window`, runs `cx.run_until_parked()` and takes the result with `ready`. That keeps one path through `gpui_kit::open_window` and its `Root` under test.

Alternative: call `gpui_kit::open_window` in every test and run the executor. Rejected: `run_until_parked` also runs store timers and RPC tasks, which changes what ~50 tests observe.

### D7. Film harness awaits the open before the first frame

`src/film/mod.rs` `open`: call `gpui_kit::open_window` inside `cx.update`, then `cx.run_until_parked()`, then `test_window::ready(..)` with today's `expect` message. This is what Kit's rendering test does on a `HeadlessAppContext`. The stepped clock is not advanced by `run_until_parked`, so frame timing in scenes is unchanged. The film's `QuickHost::install` call keeps receiving the resolved window.

### D8. Dialog call sites

Compile-driven: where a closure or function that must return `()` ends in `open_dialog` or `open_alert_dialog`, end the call with `;`. The returned `DialogId` is not used in this change.

### D9. Standing in for the skipped 0.13 stop

Since both hops land at once, the behaviour notes of 0.13 and 1.0 are checked together, by hand, on macOS, with the result recorded in tasks.md:

- focus ring only for keyboard focus;
- a theme's `selection.background` alpha is no longer capped at 0.3: look at a text selection in QueryMT Dark, QueryMT Light and three bundled themes; `src/theme/mod.rs` sets `selection` itself, and the `desktop-themes` scenarios must still hold (`cargo t-gpui` covers the colour ones);
- macOS Ctrl-F/B/H/K in a focused input; Ctrl-B with nothing focused still toggles the sidebar, Cmd-B always does (`src/ui/keys.rs` `bind_keys` binds both);
- multi-line paste into a single-line input (session title, search fields);
- focus moves scroll the control into view: Tab through Settings and the MCP server form; check the transcript does not jump under `src/ui/smooth_scroll.rs`;
- tooltips close on mouse press; inline Markdown images and Mermaid blocks in `src/ui/md.rs` and `src/ui/mermaid.rs` are laid out as before or better.

The bundled theme files are not replaced. A theme with a malformed HSL channel now fails to load instead of panicking; `every_bundled_theme_resolves_its_own_colours` and `every_bundled_theme_has_syntax_colours` in `src/theme/tests.rs` already load every file and are the check.

### D10. Driver: a feature, an alias and ids; no driver code

- `driver = ["gpui-kit/driver"]`. The driver hooks live inside `gpui_kit::open_window`, so the main window is driven with no code of ours, including a reopened one. The quick panel uses the raw `cx.open_window` and is not driven; `--quick` with no main window never reaches the hook.
- `.cargo/config.toml`: `d-gpui = "run -p querymt-gpui --features driver --"`, a debug build. `r-gpui` is a release build, where the driver never starts.
- `driver::deny_input` is not used. It is per window, and the windows that hold secrets (MCP server and provider forms) are dialogs of the main window. The protection is the three conditions in the spec.
- Ids: the driver finds only elements that call `.test_support()` and have an id. The call is safe in every build (inert without `test-support`), which is how `src/ui/session_view/composer.rs` already marks `composer-input`. This change:
  - gives the send button's wrapper in `composer_actions` the id `composer-send` and `.test_support()` (it has only a `debug_selector` today; the Kit `Button` inside does not register itself);
  - makes every sidebar entry built by `QmtApp::nav_item` findable, by turning the `#[cfg(test)]` `findable` in `src/ui/mod.rs` into an unconditional helper and applying it in `nav_item` itself rather than at the one Mesh call site. The ids are the labels `nav_item` already uses.
- Packaging stays without the feature: `.github/workflows/build.yml` builds `--profile release-gpui` with no `--features`, and `web/build.sh` likewise. A test reads both files and fails if either names the `driver` feature.

Alternative: `cfg(any(test, feature = "driver"))` around each `.test_support()`. Rejected: it adds a cfg to every site for a call that is already inert.

### D11. CI and docs

- `.github/workflows/test-gpui.yml`, job `clippy`: add `cargo check --locked --package querymt-gpui --features driver,hot-patch`. Neither feature is built in CI today. One combined step keeps it to one extra build; if `hot-patch` cannot build on the Linux runner, the step keeps `driver` alone and the limitation is recorded.
- `knowledge/development.md`: update "Web build" and "Hot-patching the UI" (crate names, pins), and add a "Driving the app" section (run with `cargo d-gpui`, `GPUI_KIT_DRIVER=stdin|socket:<path>`, `GPUI_KIT_DRIVER_SIZE`, `GPUI_KIT_DRIVER_FOREGROUND`, selectors, what is not driven). `knowledge/ui.md`: the `gpui-pre` mention in the Mermaid section.
- `skills/querymt-dev` and `.agents/skills/querymt-dev`: a short pointer to the driver for checking UI changes.
- `.agents/skills/gpui-kit` and `.agents/skills/gpui-kit-design-guides`: replace with the `skills/` directory of the gpui-kit `v1.0.0` tag, so agents stop writing the synchronous `open_window`.
- `CHANGELOG.md` "Unreleased": the behaviour list from proposal.md, under QueryMT Desktop.

## Risks / Trade-offs

- [Dropping the open task may not stop a window GPUI has already created] → The spec scenario "Toggle before the panel appears" is a test that counts windows after the executor has run. If a window can outlive a dropped task, the completion path closes it explicitly instead of relying on the drop.
- [A refused window kind may not surface as an `Err` from the task on Wayland, so the fallback never runs] → `first_to_open` is tested with a fake opener; the real refusal is checked by hand on GNOME Wayland, and by the film smoke scene for the panel on Linux CI. Cannot be verified on macOS.
- [`gpui` 0.3.0 embeds a Windows manifest by default and `build.rs` embeds the icon and version resource; two manifests fail the link] → The Windows job in `build.yml` is the check. If it fails, set `manifest_optional`/drop our manifest part in `build.rs`; our resource has no manifest today, so a clash is unlikely.
- [Official GPUI 0.3.0 differs from the `gpui-pre` 0.3.15 snapshot in ways no release note lists] → `cargo t-gpui` (about 500 tests, including rendered layout assertions), the golden session files, the film smoke scenes on macOS and Linux, and the manual pass in D9.
- [One hop hides which release caused a regression] → Accepted (D1). If a regression needs it, 0.13 can be tried on a branch with the same code, since the API changes are all 0.13's.
- [The `driver` feature puts Kit's test observation into a normal build] → Debug only, never in packaging (tested), documented as a developer tool.
- [Ctrl-B no longer toggles the sidebar in a focused field on macOS] → Native-field behaviour; Cmd-B is the documented macOS binding. Listed in the changelog.
- [Rust 1.100 minimum] → `rust-toolchain.toml` is `stable`; the first task checks `rustc --version` locally and the Nix toolchain in `flake.nix`.

## Migration Plan

Nothing is persisted and no wire shape changes, so there is no data migration. The change lands as one pull request; reverting it restores `Cargo.toml`, `Cargo.lock` and the call sites together. Developers using hot-patching reinstall the Dioxus CLI only if D2 finds a different `subsecond` version.

## Open Questions

- Whether `label:` and `role:` selectors find Kit's own buttons in 1.0 (the film notes say a Kit `Button` did not register itself in 0.12). It only decides how many more ids are worth adding later, not this change's set.
- Whether `limu-gpui` now builds against official GPUI 0.3.0, which would let the ported Mermaid painter go. A follow-up, per the non-goals.
