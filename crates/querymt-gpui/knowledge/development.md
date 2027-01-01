---
id: gpui-development
title: Building, testing and changing querymt-gpui
description: Build targets (native, wasm, Nix), where tests live and how CI runs them, hot-patching the UI under dx, golden files, the in-workspace session core, fonts, release packaging and the OpenSpec change workflow.
tags: build, test, ci, nextest, clippy, wasm, web, nix, hot-patch, hot reload, dx, subsecond, golden, fonts, session core, release, packaging, openspec, workflow
knowledge_paths: ["crates/querymt-gpui/Cargo.toml", "crates/querymt-gpui/build.rs", "crates/querymt-gpui/web/build.sh", "crates/querymt-gpui/scripts/hot-patch.sh", ".github/workflows/test-gpui.yml", "crates/querymt-gpui/src/film/*.rs", "crates/querymt-gpui/film/scenes/*.toml", "demos/README.md", "demos/film.sh", "demos/build.mjs", "demos/clips/*/scene.toml"]
knowledge_sources: ["crates/querymt-gpui/Cargo.toml", ".github/workflows/test-gpui.yml", "crates/querymt-gpui/web/build.sh"]
---

# Building, testing and changing querymt-gpui

The app lives in the QueryMT workspace as `crates/querymt-gpui` (package `querymt-gpui`).
Paths in these notes and in the GPUI OpenSpec changes (`src/...`, `tests/...`, `web/...`)
are relative to that directory unless they start with `crates/`.

## One binary crate

There is no library target: `src/main.rs` is the crate root for both the native binary and
the wasm32 build. All unit and GPUI tests live in the **bin target** (`#[cfg(test)]` modules,
some in separate files such as `src/quick/tests.rs`), so test commands need `--bins`.
Errors are plain `String`s (no `anyhow`/`thiserror`). Prefer `pub(crate)` for new APIs;
older code still has many plain `pub` items.

Windows open asynchronously (gpui-kit 1.0): `gpui_kit::open_window` and `cx.open_window` return
a task and need a `'static` builder. Production code awaits it (`open_at_startup` in
`src/main.rs`, `QuickHost`). Tests that need a window on the spot use `src/ui/test_window.rs`
(`open`: a synchronous `TestAppContext` window with the same `base::Root`; `ready`: the output of
a task that `run_until_parked` has already completed), and the film harness opens its window with
`cx.run_until_parked()` then `ready`. `startup_tests` in `src/main.rs` check that the host is
installed only after the main window exists and that `--quick` opens only the panel.

The crate is a workspace member but not a default member: plain `cargo build` at the
repository root does not build it (it needs GPUI's system libraries on Linux). Always pass
`-p querymt-gpui`.

## Commands (from the repository root)

The native binary uses Clap for `--quick`, `--agent` and `--page`, plus a positional
`LINK` (`qmt://mesh/join/…`) the OS passes when a link is opened. `--help` and
`--version` exit without starting the GUI; `--version` includes the source revision.

```bash
nix develop -c cargo run -p querymt-gpui                              # native; qmtcode on PATH becomes "Local qmtcode"
nix develop -c cargo run -p querymt-gpui -- --agent 127.0.0.1:42069   # add a WebSocket agent (also QMT_AGENT)
QMT_DEBUG=1 nix develop -c cargo run -p querymt-gpui                  # agent/RPC traffic to stderr
cargo r-gpui [--agent host:port]                                      # optimized (release profile) build and run
cargo t-gpui                                                          # tests, as CI runs them (nextest --bins)
cargo cl-gpui                                                         # clippy -D warnings
cargo fmt --all -- --check
nix develop -c crates/querymt-gpui/web/build.sh [--release]           # wasm into crates/querymt-gpui/dist
```

CI (`.github/workflows/test-gpui.yml`): clippy with `-D warnings` (plus a `cargo check` of the
`driver,hot-patch` developer features), then
`cargo llvm-cov nextest -p querymt-gpui --bins --locked` on Ubuntu, and the release web
build. `ci.yml` calls it when `scripts/ci-changes.py plan` says the app is affected: a
change to the crate, to a package it depends on (`crates/agent-session-core`,
`crates/agent-protocol-types`, `crates/querymt`, ...), to a file it reads outside its
directory (`demos/clips`, `.github/workflows/build.yml`,
`crates/querymt-utils/build_support`), to the workspace manifests, toolchain or cargo
configuration, or to the files through which `qmtcode --dashboard` embeds the web build
(`crates/agent/build.rs`, `build_support/`, `dashboard-placeholder/`, `Cargo.toml`,
`src/server.rs`, `src/acp/websocket.rs`). A manual run of the workflow can leave out the
`dashboard-embed` job with its `dashboard_embed` input. Formatting and the workspace-hack check are in
`lint.yml`. Code must compile on both native and `wasm32-unknown-unknown`: native-only
code (quick panel, processes, sockets, tray) is gated with
`#[cfg(not(target_family = "wasm"))]`. `std::time`'s clocks
compile for the browser and panic there: use `crate::session::Instant`
(`the_browser_build_reads_no_std_clock` in `src/source_budget_tests.rs` checks it).

The OpenTelemetry export to `otel.query.mt` is scrubbed by the workspace crate
`querymt-telemetry-scrub` (`crates/telemetry-scrub`, a path dependency in `Cargo.toml`, shared
with `querymt-utils`); see [updates.md](updates.md).

Saved MCP server secrets use the OS credential store through `querymt-keyring-store`
(`crates/keyring-store`, default features, so Linux also gets Secret Service and systemd
credentials) and `keyring-core`. That crate is a hakari `final-excludes` member
(`.config/hakari.toml`), so it does not pull in the workspace-hack. The browser build has no
credential store and hides the MCP items. Tests never touch the real store: they install
`store::mcp_secrets::testing::install_mock` (see [mcp-servers.md](mcp-servers.md)).

## Web build

`web/build.sh` builds on stable Rust, then runs `wasm-bindgen` and, for release
(`--profile release-gpui-web`), `wasm-opt`. The app runs single-threaded, so `Cargo.toml` lists
gpui-kit's default features without `web-threads`; with it, GPUI's web platform would pull in
`wasm_thread`, which needs a nightly feature gate (`RUSTC_BOOTSTRAP=1`). Keep
`default-features = false` on both `gpui-kit` entries (dependency and dev-dependency), or the
default turns the feature back on. The `wasm-bindgen` CLI in the root `flake.nix`
and in the CI workflows must match the `wasm-bindgen` version pinned in the workspace
`Cargo.lock`. Icons used on the web must be listed in `icon_assets!` in `src/main.rs`.

Web keyboard copy, cut, and paste use trusted browser clipboard events on GPUI's
hidden input. GPUI handles text paste; the composer handles pasted image files.
Keyboard cut only deletes after the event accepts the copied text. The app's
context-menu Paste still uses the asynchronous clipboard API, which can prompt
or be unavailable on plain network HTTP. Use the keyboard shortcut for native
browser paste. Copy buttons keep the browser write API and have a selection-based
fallback when that API is absent.

## Hot-patching the UI

For trying out UI ideas without restarting: an edit to a render function under `src/ui/`
shows up in the running window in about 2 to 3 seconds, and the open session, scroll
position and connection stay. It is opt-in developer tooling for debug native builds. The
`hot-patch` cargo feature switches on GPUI's `hot-reload` (an optional direct dependency
on the official `gpui` crate, pinned `=0.3.0`, which only carries the feature), and the Dioxus CLI (`dx serve --hot-patch`,
the `subsecond` runtime) builds each patch and sends it to the app. Default, CI, release and
wasm builds do not include any of it.

Install the Dioxus CLI, exactly version 0.7.10 (the version of `subsecond` that `gpui`
0.3.0 uses):

```bash
cargo binstall dioxus-cli@0.7.10        # or: cargo install dioxus-cli@0.7.10 --locked
nix profile install nixpkgs#dioxus-cli
```

A bare `dx` on `PATH` can be another tool (Deno installs a `dx`). The script therefore uses
`$QMT_DX`, else `~/.cargo/bin/dx`, else `dx` on PATH, and exits with the install hint if that is not 0.7.10.

Run it from the repository root; arguments go to the app, like `cargo r-gpui`:

```bash
crates/querymt-gpui/scripts/hot-patch.sh
crates/querymt-gpui/scripts/hot-patch.sh --agent 127.0.0.1:42069 --page sessions
```

Things the script does that are easy to trip over:

- `dx serve` takes the app arguments as one `--args=...` string, so an argument with a space
  is refused.
- It touches `src/main.rs` first. dx records the crate's linker arguments while cargo
  compiles it; if cargo finds the crate up to date, dx stops with `Missing linker args for
  fat link of 'querymt_gpui'`.
- dx builds into `target/desktop-dev`, not `target/debug`, so `cargo clean -p querymt-gpui`
  does not clear it.
- `RUSTC_WRAPPER=sccache` makes no difference (dx's builds are incremental, which sccache
  does not cache); the script leaves it alone.
- Killing `dx serve` leaves the app window running: quit both.

Speed, measured on an Apple Silicon Mac with the default `dev` profile: from the script to
the app's first frame about 14 s when only the crate's changes are rebuilt (the build 5 s)
and about 22 s with the crate's artifacts removed (the build 13 s); the first ever build,
with no dependencies built, took about a minute. A patch
takes 2 s for a padding change, 3 s for a new element with a handler, and the window
updates when dx prints `Hot-patching: <file> took <N>ms`. The app does not log GPUI's
`GPUI hot reload connected` line (it has no `log` bridge), so that line never shows;
`lsof -nP -a -p <app pid> -iTCP` lists a connection to dx's port (8080 by default) when it
is connected.

What patches and what needs a restart (tried on macOS with a session open):

| Change | Result |
|---|---|
| Body of a function reached from a render (`src/ui/**`) | Patched, 2 to 3 s, session kept. |
| A handler closure built in a render | Patched; the new handler runs on the next click. |
| A field added to a long-lived struct (`SessionPane`) | The app panicked (`cannot read SessionPane while it is already being updated`, exit 101) and the session was lost. Restart after changing a struct or enum that live state holds. |
| Key bindings (`src/ui/keys.rs`) | The patch applies, but the old binding keeps working and the new one does nothing. Anything registered once at startup needs a restart. |
| Code outside this crate (`crates/agent-session-core`, gpui-kit) | Not patched: dx reports `Missing rustc args for replay` and the app is unchanged. dx then refuses every later patch, including edits in this crate, so restart `hot-patch.sh`. |
| Mermaid diagrams | Still drawn after a patch and after scrolling away and back. |
| Code blocks | A change to their style (`src/ui/md.rs`, `styled`: border, radius, text size) shows at once in the open session and reverts the same way. They are still drawn with their syntax colours after other patches. |
| The quick panel (`src/quick/`) | Opens and looks right after a patch, and a patch to its own code (`src/quick/panel.rs`) shows when it is reopened. Not tried: patching while it is open, and the global hotkey. See below to run it next to another copy of the app. |

To try the quick panel while another copy of the app is running (that copy holds the global
hotkey and the `--quick` socket), give the dev copy its own socket name, which comes from `$USER`,
and forward `--quick` to it yourself. The dev copy then does not register the hotkey:

```bash
USER=hpqp crates/querymt-gpui/scripts/hot-patch.sh
USER=hpqp target/dx/querymt-gpui/debug/macos/QuerymtGpui.app/Contents/MacOS/querymt-gpui --quick
```

Keeping it working: `gpui = "=0.3.0"` in `Cargo.toml` (and the macOS dev-dependency
`gpui_apple`, the `gpui_platform_apple` crate) must equal the version gpui-kit builds, and the Dioxus CLI version in
`scripts/hot-patch.sh` must equal that `gpui`'s `subsecond`. When gpui-kit is bumped, run
`cargo check -p querymt-gpui --features hot-patch`; a version conflict means both pins move.
CI does not build with this feature. If gpui-kit gains its own `hot-reload` feature, use it
instead of the direct dependency. Background: the archived OpenSpec change
`openspec/changes/archive/2026-11-26-add-gpui-hot-patch/`.

## Driving the app

A person or a coding agent can drive the running desktop app: click, type, press keys and take
screenshots, without moving the system pointer or (on macOS) bringing the window to the front.
This is GPUI Kit's driver (the Kit guide "Driving an app" is in `.agents/skills/gpui-kit`). It
is developer tooling and is never in a packaged build.

It starts only when all three hold:

- the `driver` cargo feature is enabled (`cargo d-gpui` does it: a debug build, arguments go to the app);
- the build has debug assertions (a release build ignores the request, even with the feature);
- `GPUI_KIT_DRIVER` is `stdin` or `socket:<path>`.

It controls the windows opened through `gpui_kit::open_window`, which is the main window. The
quick panel is opened with GPUI directly (it needs a transparent root), so it is not driven and
does not appear in `windows`. With `--quick` there is no main window, so no driver starts.

```bash
# One command per line in, one JSON line out each.
printf 'windows\nwait 1500\nclick id:Mesh\nwait 500\nscreenshot /tmp/mesh.png\n' | GPUI_KIT_DRIVER=stdin cargo d-gpui
```

Elements are found by id (`id:Mesh`), or by accessible label or role. Every sidebar entry has its
label as its id (`click id:Mesh`), and the composer's send button the id `composer-send`. Other controls are found the same way
once they have an id and `.test_support()` (inert unless the `test-support` feature is on, which
the driver turns on). `GPUI_KIT_DRIVER_SIZE=1200x800` fixes the size of new windows;
`GPUI_KIT_DRIVER_FOREGROUND=1` keeps macOS's normal activation. Screenshots need GPUI's offscreen
renderer (Metal on macOS, WGPU on Linux; not available on Windows).

The same tests run headless: `TestWindowExt::click("Mesh")` in a unit test finds the same entry
(`go_to_a_page_by_its_sidebar_entry`, `send_a_prompt_by_id`). CI checks that the `driver,hot-patch`
features compile (`test-gpui.yml`), and `packaged_app_builds_without_the_driver` fails if a
release or web build line names the feature.

## Fonts

`build.rs` downloads five IBM Plex fonts from a pinned commit, verifies SHA-256 and caches
them in the OS cache dir (`QMT_FONT_CACHE` overrides). `CARGO_NET_OFFLINE=true` refuses to
download; the first uncached build needs network. The Nix build pre-fetches them.

For Windows targets `build.rs` also embeds the exe's icon (`packaging/icons/icon.ico`,
resource 1, which GPUI uses for the window and taskbar) and its version information
(`embed-resource`, a build dependency), generated from the same version as
`QMT_BUILD_VERSION`. When the `CI` environment variable is set a failure to embed it fails
the build; elsewhere a missing resource compiler is only a warning. The crate's platform
dependencies include `libc` on Unix and `windows-sys` on Windows, both for
`src/agent_lifetime.rs` (see [updates.md](updates.md)).

## Golden session files

`src/session/golden.rs` compares projected transcript rows with `tests/golden/session/`.
A deliberate change of what rows show: rerun with `UPDATE_GOLDEN=1` and review the diff.
The same test replays the session core's seeded golden cases
(`querymt_agent_session_core::testing::golden_cases()`), so a change to the core that alters
rows shows up here in the same pull request.

## Session core

`querymt-agent-session-core` is a path dependency (`crates/agent-session-core`). There is no
pin to bump: a change to the core or to `querymt-agent-protocol-types` must keep
`cargo t-gpui` green.

## Filming demo clips

`src/film/` (test-only; archived OpenSpec changes `2026-11-26-spike-gpui-demo-film` and
`2026-11-26-add-gpui-film-scenes` under `openspec/changes/archive/`)
renders the real `QmtApp` offscreen, frame by frame, on GPUI's `HeadlessAppContext` with a
stepped fake clock, and pipes the frames to `ffmpeg`. A clip is a **scene file** (TOML) read
at run time, so editing one needs no recompile. The film tests are `#[ignore]`d, so
`cargo t-gpui` and CI never run them; only the scene, agent, timing and mask unit tests and
the composer-id, selector and kit-button-id tests run there. Those tests open a real (headless) window, so on Linux they need a
Vulkan or GL driver; on a machine without a GPU, install Mesa's software Vulkan driver
(`mesa-vulkan-drivers`, lavapipe), as the CI `test` job does.

```bash
QMT_FILM_SCENE=crates/querymt-gpui/film/scenes/smoke.toml \
  cargo nextest run -p querymt-gpui --bins --run-ignored only \
  -E 'test(=film::film_scene)' --no-capture
```

- Needs `ffmpeg` with `libx264` and `libvpx-vp9` (and `ffprobe`, to inspect) on `PATH`.
- Environment: `QMT_FILM_SCENE` (a path relative to the repository root, or absolute; the test
  fails with a message when unset), `QMT_FILM_OUT` (output base, default `target/film/`),
  `QMT_FILM_AGENT` (`host:port` of a seeded world; overrides the scene's `address`),
  `QMT_FILM_PANEL_CODEC=prores` (panel track as ProRes 4444 `panel.mov` instead of VP9 alpha).
- The harness needs gpui-kit's `driver` feature, which `Cargo.toml` enables on the
  **dev-dependency** only (selector targets, below); the driver never starts there, because that
  takes `GPUI_KIT_DRIVER`, and a packaged build does not get the feature.
- Harness scenes live in `crates/querymt-gpui/film/scenes/`: `smoke.toml` (the harness's own
  check, also `film::smoke_scene`) and `smoke-panel.toml` (the quick panel). Scenes for demo
  videos live with their clip, in `demos/clips/<clip>/scene.toml`, for example
  `demos/clips/switch-model/scene.toml`.

### Demo videos

`demos/` turns filmed scenes into finished 1920x1080 videos (window frame, cursor, zoom, captions,
title cards) with HyperFrames: `demos/film.sh <clip>` films, assembles and renders. See
`demos/README.md` for the prerequisites, how to add a clip and the composition variables.
`demos/webp.sh <clip>` turns a rendered clip into an animated WebP for the GitHub README, which
cannot play video from another host (cards cut, 960 px, 15 fps, quality 75; `--var drift=false` for a
smaller one); the `readme-ask` clip is made for it. A scene can click the turn's diff pill
through the test-only id `turn-diff-pill`. A clip with a `backdrop.html` shows that desktop instead
of the app window (the quick panel over another app).
`film.sh`'s MP4 is a near-lossless master. `demos/web.sh <clip>` encodes it for streaming (AV1 and
H.264 faststart MP4s, a poster of the first frame of the footage after the title card, and in
`web.json` the footage range and the scene's captions on the master's timeline), and `demos/publish.sh <clip>` uploads those and the WebP under
content-hashed names to Cloudflare R2 (`https://store.query.mt/demos/`) and updates
`demos/manifest.json` there, which the website reads; videos are never committed. Setup and details:
"Serving on the web" and "Publishing" in `demos/README.md`.

### Scene format (`version = 1`)

```toml
version = 1
name = "switch-model"              # output folder and file stem
fps = 30
size = [1280, 800]                 # logical; captured at the test window's 2x
theme = "dark"                     # "dark" | "light"
accent = "orange"
panel = "track"                    # "track" (separate alpha track) | "composite"
anchor = { x = 0.5, bottom = 0.15 } # where the panel sits in the main canvas
stills = [0, 90]                   # frames also written as still-<frame>.png

[world]
kind = "fixture"                   # "fixture" | "agent" (seeded from a running qmtcode)
agent_title = "qmtcode"
cwd = "/workspace/demo"
model = "anthropic:claude-sonnet-5-5"
models = [{ id = "anthropic:claude-sonnet-5-5", label = "Claude Sonnet 5.5", provider = "anthropic" }]
sessions = [{ id = "s-1", title = "Refactor the parser", cwd = "/workspace/demo", updated = "2026-11-20T10:00:00Z", phase = "idle" }]
session = { id = "film", title = "Streaming replies" }   # open in the main pane; omit for the Start page

[[step]]
at = 0.3                           # seconds from the start; or `after = 0.5` = after the previous step ends
type = "How do I stream a reply into a GPUI view?"
cps = 18                           # characters per second (default 18)
caption = "Ask anything"           # `caption` and `window = "main" | "panel"` go on any step

[[step]]
after = 0.3
press = "enter"

[[step]]
after = 0.4
stream = """## Streaming a reply
..."""
wps = 9                            # words per second (default 9)

[[step]]
after = 0.2
end_turn = "end_turn"              # stop reason; answers the held session/prompt

[[step]]
at = 6.0
end = true                         # the last frame; required, and last
```

- One action key per step: `wait` (seconds), `type`, `press`, `click`, `hover`, `scroll`
  (`{ target, dx, dy }`), `quick_open`, `quick_close`, `stream`, `tool_call` (`{ id, title,
  kind, status, content }`), `state` (`"running"` or `"idle"`), `end_turn`, `notify` (`{ method,
  params }`, raw JSON), `mark` (`{ name, target }`), `drag` (`{ from, to }`), `right_click` and `end`.
- `drag` presses the left button at `from`, moves to `to` and releases it there, as raw
  events with a frame after each (a text selection hit-tests what the last frame painted);
  `right_click` presses and releases the right button (the text menu)
  (`film/scenes/message-quotes.toml` uses both).
- Targets (`click`, `hover`, `scroll`, `mark`, `drag`'s ends, `right_click`, and `type`'s `into`): an element id
  (`"composer-input"`, `"find-close"`), resolved with `TestWindowExt::find` in the step's window;
  a **driver selector**, a string that starts with `id:`, `label:` or `role:`, in the grammar of
  the Kit driver below (`'label:"Search models"'`, `'role:listboxoption label:docs'`,
  `'role:button label:Save within=dialog'`, `nth=1`; quote a label that has spaces, and use a TOML
  literal string to keep the quotes); or `{ at = [x, y] }` in logical window pixels. A selector
  is resolved by `gpui_kit::driver::Session` (the same code as the running app's driver, so a
  selector can be tried there first with `find`): the one match, else the one visible match,
  else the film stops and lists the paths; the click goes to the match's centre as raw mouse
  events. Debug selectors cannot be targeted: on a `HeadlessAppContext` window their bounds are
  private to GPUI.
- Validation runs before frame 0, and errors name the step index and key: times may not go
  back, one action per step, `end` last, a seeded world takes no agent steps, `window =
  "panel"` needs an earlier `quick_open` and no `quick_close` since. A step overlapping a
  running `type` or `stream` is allowed.
- Durations: `type` lasts chars / `cps`, `stream` words / `wps`; times round to whole frames and
  the clip lasts up to the `end` step's frame. Typing and streaming deliver one chunk per frame
  (a reply is cut at whitespace only).

### The fake agent

A fixture world has no agent: the harness answers the app's requests every frame, as the
quick-panel tests do. `session/new` gets the world session's id (else `q1`); `session/prompt`
is held open until `end_turn`, and is acknowledged by echoing the prompt as
`user_message_chunk` (with the request's `client_prompt_id`), as a real agent does, which
turns the app's "Sending prompt…" row into the user's message; everything else gets `{}`.
`stream`, `tool_call`, `state` and `notify` target the open turn's session, else the world's.
A prompt typed into the composer and sent with Enter therefore goes through the app's real send
path. A seeded world (`kind = "agent"`) talks to the real agent instead and refuses agent steps.

### Chat, models, MCP and replies in a scene

More of the world is scripted for the clips of the picker, the recipes, MCP and the team:

```toml
type = "paste a link"             # a `type` step may say where: `into = "model-search"`
[world]
new_session = "q1"                 # what `session/new` answers when the world session must stay (the quick panel's chat)
sessions = [{ id = "s-1", title = "Billing", phase = "tools",
  plan = [{ content = "Port the tax rules", status = "completed" }],            # the todo list the session list reports
  model = "anthropic:claude-sonnet-5-5",       # the model the load reports (the panel header and composer show it)
  history = [{ user = "...", agent = "...", command = "cargo test", output = "ok" },
             { user = "...", command = "make", live = true }] }]   # what `session/load` replays; `live` = still running
models = [{ id = "...", label = "...", provider = "...", node_id = "n1", node = "odin-gpu", source = "...", recipe = "...",
  context = 1000000 }]            # the picker's context size (`1M`); left out it shows none: right for a local model only
[world.capabilities]               # merged into `_querymt/capabilities`
[world.mcp]                        # saved MCP servers, with a mock credential store
[[world.reply]]                    # answer a request: method, when (params subset), after (seconds), result or error,
method = "..."                     # delay, times, and `progress` notifications every frame while it is held back
```

- A prompt's run id is per turn: `r0` before any prompt (a scripted opener), `r{n}` after the nth.
- Keyed ids: a target written `name|key` is the element id `name` with that key:
  `share-mode|<peer>-custom`, `save-grant|<peer>`. Rows of the pickers are found by their accessible
  name, not an id: a model row is `role:listboxoption label:"<model label>"` (a recipe row, its
  title), an MCP row `role:listboxoption label:<server name>`, the picker's search field
  `label:"Search models"`. Button ids: `s-model`, `s-mcp`, `s-attach`, `composer-options-wrap`,
  `open-delegates`, `mcp-picker-done`; mesh rows are `machine-<label>`. A kit `Button` registers
  under its own id (`join-submit`, `mesh-confirm-ok`; pinned by
  `a_kit_button_is_found_by_its_own_id`), but takes no `.test_support()` call: use its id as is.
- A listed session whose `phase` is not `idle` loads as running (`runtimeStatus.phase`, run id `r-live`), so
  the quick panel draws its edge light when it opens it; scripted notifies for it carry `runId = "r-live"`.
  A `live` turn has a running command (no result) and its `agent` text as the streamed-so-far reply; a
  `cam@` mark with `window = "panel"` and a point target frames the panel.
- `plansChanged` notifications (`notify = { method = "_querymt/session/plansChanged", ... }`) advance a
  listed session's plan, which the quick panel's session list draws as a progress bar.
- Sessions that come and go while the clip runs (`film/sessions.rs`): a listed session takes
  `appears`, `done` and `archived` (seconds of the clip, in that order) and `node = { id, label }`
  (the mesh peer that owns it). With any of these in the world, the fixture agent answers the
  catalog's `session/list` (root scope, not the pinned list or a parent's children) from the
  sessions at that moment, as a real agent's default list does: a session is listed from
  `appears` on, at work until `done` (its `phase`, or `model` when that is left at `idle`), and
  `archived: true` from `archived` on, which takes its row out of the open sessions. The harness
  also sends `_querymt/session/runtimeChanged` when a session starts and when it finishes, so the
  app re-reads the list through its own debounced refresh (1.2 s after a notification; rows arrive
  in batches) and a spinner stops at once. A session with `appears` and no `updated` is listed
  with the current time, so its row says `now`. A `node` turns the app's "show sessions of this
  peer" preference on for it. A scene without these keys is as before: the list is seeded once
  and `session/list` gets `{}`. The session a scene starts itself (`q1`) can be listed too, with
  `appears` at its launch: that gives its row a title and stops its spinner at `done`.
- A sidebar session row is a target: `open-session|<session id>` (test builds only). The list
  keeps its place when rows arrive above it (GPUI's list anchors on what is in view), so a scene
  that wants the newest rows in view scrolls the list after each batch
  (`scroll = { target = { at = [120, 520] }, dx = 0.0, dy = 4000.0 }`), as `demos/clips/swarm` does.
- A file an agent writes shows its path with `rawInput = { path = "..." }` on the `write_file`
  row, and the turn's diff pill (`turn-diff-pill`) is there while the turn still runs: clicking
  it opens the changes beside the chat, and Escape closes them (`demos/clips/adhoc-agents`).
- The panel window gets `simulate_next_frame` after each frame (`Film::draw`): it asks for its height
  from a next-frame callback, which the headless platform otherwise never runs, so a sheet such as the
  session list (Cmd+P) would stay in the bar's height.
- The film test needs more than nextest's 120 s for a long clip: `.config/nextest.toml` gives
  `film::film_scene` 60 s periods x 10.

### Clicks that do not zoom

A `click` step with `zoom = false` moves the cursor and clicks, but the composition does not push in
to it (the timing file marks the event `no_zoom`). Use it for a click that only navigates, such as
the sidebar's Mesh entry (id `Mesh`), so the clip stays wide until the click that matters. The key is
refused on any other step.

### Marks that annotate or direct

A `mark`'s name tells the composition what to do with it (`demos/shared/app-clip.html`, `markKind`);
the harness only records the name and the target's bounds. A plain name is a zoom point. `spot:<label>`
dims the window around the target and `call:<label>` puts a halo on it; neither zooms, and
`spot@1.6:<label>` keeps the annotation for 1.6 s (default 2.2 s). `cam@<zoom>[/<seconds>]` is a camera
shot (frame the target at that zoom, taking that long; default 1 s) and `drift@...` the same shot
marked as optional; a scene with camera marks directs every shot itself and the zoom rules are off.
`show:<id>` brings in the elements of the clip's `backdrop.html` that have `data-show="<id>"` (a window
another app opens), for a clip with `"desktop": true` in its `clip.json`, where the app window stays
in front of that desktop ("A desktop around the window" in `demos/README.md`).
`demos/README.md` ("Effects") has the rules for composing shots; the main one is to use few. `press` steps need nothing: the
composition shows their `key` as key caps.

### Starting on the Start page

A fixture world without `session` opens on the Start page, ready to use: the world's `model` counts as
the one chosen for new sessions (so "Finish setup" does not show) and `agent_title` names the agent.
A scene clicks the prompt by the test-only id `start-prompt` and then types; a click on the Start
button (`start-launch`) or Enter sends it through the app's real path, and the scripted agent answers
`session/new` with the id `q1`, so `notify` steps for the new session use `sessionId = "q1"`. See
`demos/clips/readme-ask/scene.toml`.

### The bundled agent and the Mesh page

A fixture world can open on a page and stand in for the bundled `qmtcode`, so a clip can
film the Mesh page's mesh switch through the app's real path (click, restart confirmation,
`set_mesh_enabled`, command-line rewrite, `connect`):

```toml
[world]
page = "mesh"                      # "start" | "sessions" | "agents" | "mesh" | "settings"; an open `session` stays open behind it
process = "qmtcode --acp"          # the agent is the bundled local qmtcode with this command line

[world.mesh]                       # what it reports once started with `--mesh`
hostname = "studio.local"
peer_id = "12D3KooW..."
relays = ["https://relay.query.mt/"]
transport = "iroh"                 # mesh transport, on [world.mesh] and each node (default "iroh")
restart_delay = 2.0                # seconds the restart shows "Turning mesh on..." (default 1.5)
nodes = [{ id = "...", label = "thor", active_sessions = 2, capabilities = ["sessions"] }]
```

With `process`, the store's mesh switch is on (`MeshSwitch::new(true)`) and the agent's
capabilities say `features.mesh = false`. No process is started: in test builds
`transport::connect` asks `transport::fake` first, and the harness installs a connector that
hands the restarted agent a channel pair instead (`film::Spawned`). `agent::process_answer`
answers it like `qmtcode --acp [--mesh]`: `features.mesh` only with `--mesh` in the command
line, then `_querymt/mesh/status`, `nodes` and `listInvites` from `[world.mesh]`, and
`session/list` with the world's sessions (it returns `None` for anything else). It answers
once `restart_delay` has passed since it was started. A prompt or a new session on the
restarted agent is answered by the scene's fixture agent, so the same `stream` and `end_turn`
steps script a turn after the restart: `Film::process_turn` remembers the open prompt's id and
the process's channel, and the `end_turn` reply goes there.

The mesh page redesign (OpenSpec `redesign-gpui-mesh-page`) added these keys, all test-only:

```toml
[world]
clipboard = "qmt://mesh/join/..."        # text on the clipboard before frame 0 (the Join dialog offers it)

[world.mesh]
created_url = "qmt://mesh/join/..."      # the link `createInvite` answers with
joined = [{ id = "m1", name = "studio" }] # meshes already joined (`scopes` of `mesh/status`); with any
                                          # of these or an `invite`, `querymt/mesh/leave` is advertised and answered
invites = [{ id = "i1", mesh_name = "studio.local", expires_in = 18000, max_uses = 1 }]  # usable invites `listInvites` returns

[world.mesh.invite]                      # the invite a pasted link opens: `inspectInvite` and `join` answer from it
mesh_name = "studio"
inviter = "12D3KooW..."
expires_in = 86460.0                     # seconds (default 86460)
join_delay = 1.5                         # seconds the inviter takes to answer the join (default 1.5)
join_error = "inviter unreachable"       # fail the join with this message (read by its words, like an older agent)

[world.mesh.share]                       # the agent manages mesh access v1: getPeerAccess/setPeerAccess/setPeerQuota
providers = [{ id = "llama-cpp", models = ["a", "b"] }]
```

With an `invite`, `nodes` are reported only after the join, so peers appear after it. `leave` removes a
mesh from `scopes` and, once none is left, the peers. Click/zoom targets (test-only ids): `mesh-invite-open`,
`mesh-join-open`, `invite-create`, `invite-copy`, `join-submit`, `join-next-access`,
`join-next-sessions`, `join-show-mesh`, `join-restart-ok`, `mesh-action-ok`
(revoke and leave confirmations), `machine-<name>` rows. Targets for the clicks: `mesh-enable`, `mesh-disable`, `mesh-confirm-ok`.
These are kit buttons, found by their own id (the old `*-target` wrapper divs and `findable_button`
are gone); the restart confirmation appears only when the world has an open `session`.
See `demos/clips/mesh-enable/`.

### Outputs

`$QMT_FILM_OUT/<name>/` holds `main.mp4` (H.264, 30 fps, 2x capture), `<name>.film.json` and
`film.js` (the same object as `window.QMT_FILM = {...};`), `still-<frame>.png` for `stills`, and
`panel.webm` (or `panel.mov`) when the scene opens the panel in `track` mode. The timing file
(`version = 1`) has `fps`, `frames`, `scale`, `canvas`, `tracks` (one per window: `file`,
`size`, `anchor`, the `visible` frame ranges and `bounds` as `[frame, x, y, w, h]` where the
size changed), `events` (every input and agent step: `frame`, `t`, `kind`, `window`, `target`,
`rect` in logical pixels and `pct` in % of the window's canvas, `text`, `key`, `until`), `marks`
and `captions` (each lasts until the next one). For the panel, `rect` and `bounds` are in its
track's canvas (or the main canvas in `composite` mode), not raw window coordinates.

### The quick panel

The film world installs `QuickHost` when a step uses the panel (`prefs.quick.enabled` stays
off, so no hotkey or tray starts) and opens it with `host.show`. The panel films with its opaque
"Reduce transparency" chrome (`Chrome::solid()`); there is no native material (Liquid Glass or
visual effect), edge light, window shadow, global hotkey, tray or dragging.

- `panel = "track"`: its own track on a fixed canvas of `quick::panel::WIDTH` x `MAX_HEIGHT`
  (680 x 760 logical), bottom-centred, encoded as VP9 with alpha (`yuva420p`, `alpha_mode=1`).
  Capture is opaque (the offscreen Metal renderer clears to alpha 1), so the harness multiplies
  the alpha by a rounded-rectangle mask at `chrome::RADIUS`; the track is fully transparent
  while the panel is closed, and has as many frames as `main.mp4`. ffprobe's native VP9 decoder
  ignores the alpha plane: decode with `-c:v libvpx-vp9` to see it.
- `panel = "composite"`: the masked panel and a soft shadow are blended onto the main frame at
  the scene's `anchor`, into `main.mp4` alone.
- The test window changes its size on `resize` without telling GPUI, so `Film::draw` calls
  `Window::bounds_changed` when the viewport differs from the bounds (the panel grows with its
  chat; without it only the bar is laid out).
- Inside the panel, `type`/`press` steps carry no target while it is only a bar: the bar's
  textarea has no element id that `find` resolves. Use a point target.

### Limits

- The composer's input has the element id `composer-input` (`.id(..).test_support()` in
  `ui/session_view/composer.rs`; a plain id is not found by `find`, and `test_support` is inert without
  the kit's `test-support` feature). The id is unscoped, so a scene with split panes cannot
  tell composers apart.
- The window is 1280x800 logical at the test platform's 2x scale, with no OS frame or traffic
  lights. The theme and accent come from the scene (`prefs.dark` and `prefs.accent` in memory,
  because the test window's appearance is light). Capture takes 125-145 ms per frame (Apple
  M-series, Metal, unoptimized build), so a clip renders slower than real time. On macOS the
  text system is `gpui_apple::AppleTextSystem`, a macOS-only dev-dependency, because
  `current_platform` builds a `MacPlatform`, which panics off the process main thread. Find in
  session does nothing on an empty transcript.
- A seeded world (`kind = "agent"`: `launch::websocket_fixture` and the real
  `AgentsStore::connect`, waiting up to 20 s for sessions and models) is not reproducible: the
  frame shows the agent's real sessions, and the store re-lists them after scripted updates.
  Point it at a qmtcode with a demo workspace.
- Linux (wgpu) and Windows filming are untried; the composer-id test runs everywhere but is
  unverified on Linux CI.

## Releases

The app ships with the main QueryMT release and nightly (`.github/workflows/build.yml`) as
`QueryMT-Desktop-<version>-<platform>` bundles plus `querymt-desktop-web-<version>.tar.gz`.
The version is the workspace version; CI passes the exact release or nightly version as
`QMT_VERSION`, which `build.rs` exposes as `QMT_BUILD_VERSION` (the `util::APP_VERSION` the
app reports instead of `CARGO_PKG_VERSION`).
Native release builds use the `release-gpui` profile (size-optimized, fat LTO, abort on
panic) and are packaged by `scripts/package/{macos,windows,linux}.sh`, which also put the
bundled `qmtcode` beside the app. The release and nightly workflows write and sign the
`release.json` the app updates itself from (`scripts/release/write-release-json.sh` and
`scripts/release/sign-release-json.sh`, under the repository root's `scripts/`); the app side is in [updates.md](updates.md).

The web build is also the `qmtcode --dashboard` UI: the `dashboard` feature of
`querymt-agent` embeds it. `crates/agent/build.rs` (`build_support/gpui_web.rs`) builds
this crate for wasm32 with `release-gpui-web` in `target/querymt-gpui-web`, unless
`QMT_UI_DIST` names a prebuilt directory (CI passes the `desktop-web` job's output; Nix
passes `packages.querymt-gpui-web`). A web-breaking change here therefore breaks
`cargo build -p querymt-agent --features dashboard` without `QMT_UI_DIST`; the
`dashboard-embed` job in `test-gpui.yml` builds that path, serves the page from
qmtcode and checks in headless Chrome that the app starts. The agent's own checks
(`cargo t-agent`, `cargo cl-agent`, `test-agent.yml`) use `dashboard-server`, which
serves a placeholder page and never builds this crate.

The embedded files are stored gzipped (`compress_assets` in `gpui_web.rs`: text and wasm
over 1 KiB become `<name>.gz`), and `crates/agent/src/server.rs` sends them with
`Content-Encoding: gzip`, `ETag` and `Cache-Control: no-cache` (304 on a matching
`If-None-Match`). The `Content-Type` comes from the requested name, so the wasm stays
`application/wasm`.

## Restructuring large modules

The OpenSpec changes `restructure-gpui-large-modules` and `finish-gpui-restructure` (both
under `openspec/changes/archive/`) split the oversized files (`src/store.rs`,
`src/ui/session_view.rs`, `src/ui/model_picker.rs`, `src/ui/mesh_sharing.rs`,
`src/ui/keys.rs`) and regrouped the state of `QmtApp` and `SessionPane`. Three things keep
them split.

**The tool is gone.** Both changes used `gpui-restructure`, a standalone helper package
(SCIP index, `move`, `regroup`, `check`) that was never part of the workspace or CI. It was
deleted once the changes were archived, because it needs a rust-analyzer SCIP index and
would drift from the code. To restore it, run `git checkout 71d5c5717 -- crates/querymt-gpui/tools`.
Its plans, with the notes on how each regroup was done, are in the archived changes' `plans/`
directories.

**The lint.** `cargo cl-gpui` runs clippy over every target with `-D warnings`. `Cargo.toml`
turns on `too_many_lines`, `cognitive_complexity` and `allow_attributes_without_reason`, and
`clippy.toml` sets `too-many-lines-threshold = 241` and `cognitive-complexity-threshold = 31`.
Each value is the worst function the crate has today, so no function gets longer or harder to
follow; lower a value when its worst function shrinks, never raise one. The cognitive-complexity
score also counts macro expansions (`tracing` spans, `json!`, local `macro_rules!`), and the
Linux CI can score a function higher than a macOS build does (`load_details` was 19 locally and
37 on CI), so a function near the limit can fail on CI only: split it early. `too_many_arguments`
keeps clippy's default of 7. When a function is too long, too tangled or takes too many
parameters, split it (a view struct read once, then one function per region, as in
`ui/start/regions.rs`); do not suppress the lint. Every `#[allow]` and `#[expect]` needs a
`reason`. Clippy cannot count file size, struct size or suppressions, so `source_budget` does.

**The budget.** The `source_budget` test (`src/source_budget_tests.rs`, in `cargo t-gpui`)
fails when:

- a file has more than 2,000 production lines (whole test files and the bodies of inline
  `#[cfg(test)] mod name { .. }` blocks do not count), or a file in its exceptions table is over
  its ceiling or more than 500 lines below it (lower the ceiling, and drop the entry once the
  file is under budget);
- `impl AgentsStore` appears outside `src/store.rs` and `src/store/`;
- `too_many_lines`, `cognitive_complexity` or `type_complexity` appears inside an `allow(..)` or
  `expect(..)` (it blanks strings and comments first, so a `reason` or a doc mention does not
  count);
- a file has more `#[expect(clippy::too_many_arguments)]` than its entry in `ARGUMENT_DEBT`
  allows. Those are parameter lists waiting for a view struct; the table only shrinks, and a
  fixed function drops its attribute (clippy fails the unfulfilled `expect`) and lowers the entry;
- a struct has more than 35 fields, or more than its ceiling in `FIELD_EXCEPTIONS`
  (`QuickPanel`, `SessionView`, `Prefs`). Regroup the fields as `QmtApp` was;
- a size is written in plain pixels (`px(24.)`, `.border_2()`) instead of `kit::rpx` or
  `kit::ui_px`, and the file has no entry for it in `PLAIN_PIXELS`: it would not follow the
  interface size (the test `sizes_follow_the_interface_size`; see Typography in
  [ui.md](ui.md)).

Never raise a ceiling: split the file or the struct.

Move commits contain only moves and the `mod`, `use` and visibility edits the compiler asks
for, and land as merge commits (never squashed) so that `git blame -C -C -M` and
`.git-blame-ignore-revs` keep working.

## Changing behaviour: OpenSpec

Non-trivial changes go through OpenSpec in the repository root (`openspec/`, skills
`openspec-propose`, `openspec-apply-change`, `openspec-archive-change`):

- `openspec/specs/<capability>/spec.md`: accepted behaviour.
- `openspec/changes/<change>/`: `proposal.md`, `design.md` (numbered decisions D1, D2, …
  that module docs cite; every change starts at D1, so name the change when citing one
  that is not the file's usual one, see [README.md](README.md)), `tasks.md`, and delta
  specs.
- Archiving moves a change to `openspec/changes/archive/<date>-<change>/` and merges its
  delta specs into `openspec/specs/`.

## Repository knowledge

These notes are indexed by QueryMT's repository knowledge (the root `.qmt/knowledge.toml`).
After moving files or rewriting a note, run the check:

```bash
cargo run -p querymt-agent --example repository_knowledge -- --root . check
```
