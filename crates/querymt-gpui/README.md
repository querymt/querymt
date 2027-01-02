# QueryMT Desktop (querymt-gpui)

GPUI rebuild of QueryMT Desktop. One Rust UI, two targets: a native window and a web app
(wasm + WebGPU/WebGL2), wired to real agents over ACP. It lives in the QueryMT workspace
(package `querymt-gpui`) and uses `querymt-agent-session-core` from it by path. Commands below
run from the repository root.

## Ask a temporary question

In an open chat, type `/btw` followed by a question and send it, even while the
agent is working. Choosing `/btw` from the command palette prefixes your whole
draft. The question includes pending quotes and comments as well as attached
pictures, PDFs and text files (including JSON). Ordinary file limits apply;
whether a PDF works depends on the selected provider. A refusal before the
answer starts returns the submitted input without replacing newer edits.

The selected model sees the question and committed context up to the last
complete step. It cannot run tools for the question. The answer stays in that
chat while you navigate and renders Markdown like an ordinary chat reply. Dismissing
it or explicitly reloading clears it. If the agent disconnects, finished answers stay,
partial answers are marked interrupted, and an unanswered question returns to the draft.
The exchange is not added to history or later model requests, but its usage
is counted. The optional developer traffic log still shows your own traffic.
Connect directly to the owning agent for a session on another machine; using
remote inference from a locally owned session does not block `/btw`.

## Native

```bash
nix develop -c cargo run -p querymt-gpui                              # qmtcode on PATH (or bundled) is added as "Local qmtcode"
nix develop -c cargo run -p querymt-gpui -- --agent 127.0.0.1:42069   # add a WebSocket agent (also QMT_AGENT=...)
QMT_DEBUG=1 nix develop -c cargo run -p querymt-gpui                  # log agent/RPC traffic to stderr
cargo r-gpui                                                          # optimized build (release profile), then run
cargo r-gpui --agent 127.0.0.1:42069                                  # same, plus a WebSocket agent (host:port, ws:// or wss://)
cargo t-gpui                                                          # tests (nextest, bin target)
cargo cl-gpui                                                         # clippy -D warnings
```

Agents are stored in `~/.config/querymt-gpui/state.json` (the platform's config directory on
macOS and Windows). The location does not depend on the app's installed name, so state carries
over from earlier builds.

### Local qmtcode

A process agent whose command starts with the bare program `qmtcode` runs the copy bundled with
the app first, then the first `qmtcode` on `PATH`. A command with a path (`/opt/qmt/qmtcode --acp`)
or any other program runs as written. The agent log says which copy started ("bundled" or
"PATH") with its full path and pid. The "Local qmtcode" agent (`qmtcode --acp`) is added on every
start when a bundled or `PATH` copy exists; deleting it keeps it deleted, and Reset app data brings
it back.

The app looks for the bundled copy next to its executable and in `../lib/querymt-gpui/`:

| Install | qmtcode |
|---|---|
| macOS | `QueryMT Desktop.app/Contents/MacOS/qmtcode` |
| Windows | `qmtcode.exe` next to `querymt-gpui.exe` (`%LOCALAPPDATA%\Programs\QueryMT Desktop`) |
| deb, AppImage | `usr/lib/querymt-gpui/qmtcode` (not on `PATH`) |
| Nix | `lib/querymt-gpui/qmtcode` |

### Run or install with Nix

```bash
nix run github:querymt/querymt#querymt-gpui                   # build and run without installing
nix run github:querymt/querymt#querymt-gpui -- --agent 127.0.0.1:42069
nix profile install github:querymt/querymt#querymt-gpui       # install (adds a "QueryMT" launcher entry)
nix build .#querymt-gpui                                      # local checkout: ./result/bin/querymt-gpui
```

The package embeds the pinned IBM Plex fonts (pre-fetched, since the Nix build has no network),
installs a desktop entry and icon, and wraps the binary with the Vulkan/Wayland/X11 libraries GPUI
loads at runtime.

### Release

```bash
nix develop -c cargo build -p querymt-gpui --profile release-gpui   # target/release-gpui/querymt-gpui
```

Releases ship with QueryMT's own nightly and stable releases (`.github/workflows/build.yml`):
`QueryMT-Desktop-<version>-<platform>` installers (dmg and app.tar.gz, Windows setup exe,
AppImage and deb) plus `querymt-desktop-web-<version>.tar.gz`. The packaging scripts are in
`scripts/package/`; the app reports the release version CI passes as `QMT_VERSION`.

Each installer bundles the qmtcode built by the same release (the static musl build on Linux).
The scripts take it from `QMTCODE_BINARY`: unset is an error under `CI` and a warning elsewhere,
where the installer is built without qmtcode. `scripts/release/check-bundles.sh <target> <version>`
checks the produced installers for it, and CI fails the build when one lacks it. To package
locally:

```bash
cargo build -p querymt-gpui --profile release-gpui --target aarch64-apple-darwin
cargo build -p querymt-agent --release --example qmtcode --target aarch64-apple-darwin   # features as in build.yml
QMTCODE_BINARY=target/aarch64-apple-darwin/release/examples/qmtcode \
  bash crates/querymt-gpui/scripts/package/macos.sh 0.0.0 aarch64-apple-darwin
```

The app is named "QueryMT Desktop" (the Rust package stays `querymt-gpui`):

| Platform | Identity |
|---|---|
| macOS | `QueryMT Desktop.app`, bundle identifier `mt.query.desktop` |
| Windows | install folder and uninstall entry "QueryMT Desktop"; setup removes an earlier "QueryMT GPUI" install silently |
| Linux | deb package `querymt-desktop` (replaces and conflicts with `querymt-gpui`), desktop entry "QueryMT Desktop" |

On macOS an earlier GPUI test install, `QueryMT.app`, is not replaced: delete it by hand.

The desktop has only a binary target: no application `.so`, `.dylib`, `.dll`, or
`.rlib` is built. Rust dependency archives remain internal Cargo build artifacts.
The `release-gpui` profile (root `Cargo.toml`) uses `opt-level = "z"`, full LTO, one codegen
unit, no debug symbols, and abort-on-panic (a panic terminates the app instead of unwinding).
System graphics/windowing libraries are still required; this is not a fully static
portable Linux binary. Size optimization can reduce peak throughput; use debug
builds when you need symbols and panic backtraces.

### Quick panel

A small floating chat you open from any application, for a quick question, nudging a running
session or answering its permission prompt, without changing what the main window shows.
Desktop only: the web build has no quick panel.

Turn it on in **Settings → General → Quick panel**. It is off by default. While it is on:

- A global shortcut toggles the panel: **Option+Space** on macOS, **Ctrl+Alt+Space** on Windows
  and Linux. Change it in the same row (click the shortcut, press the new keys). If the shortcut
  is taken by another application, Settings says so and the previous shortcut stays active.
- **Esc**, the shortcut again, or clicking another window closes the panel. Reopening it within
  15 minutes returns to the same conversation and draft; after that it starts on a new quick chat.
- **Enter** sends, **Shift+Enter** breaks the line, **Cmd+Enter** (**Ctrl+Enter** elsewhere) opens
  the session in the main window.
- Closing the main window does not quit the app. A tray icon offers *Open QueryMT*, *Quick panel*
  and *Quit*.

`--quick` toggles the panel of the running instance and exits (it does not start a second app).
When nothing is running it starts the app with only the panel open:

```bash
cargo run -p querymt-gpui -- --quick   # from a checkout
querymt-gpui --quick              # installed binary
```

Without the quick panel enabled, `--quick` is an ordinary start.

**Wayland.** There is no global shortcut API on every compositor. QueryMT asks the desktop's
GlobalShortcuts portal for the shortcut (KDE Plasma, GNOME 48 and later; the desktop may ask you to
approve it). Where there is no such portal, Settings says the shortcut is unavailable. Bind the
command `querymt-gpui --quick` to a key in your desktop's own keyboard shortcut settings instead
(on GNOME: *Settings → Keyboard → Custom Shortcuts*).

**Linux tray.** The tray icon uses the StatusNotifierItem D-Bus protocol: no GTK or
libappindicator is needed, but the desktop must show such icons (KDE and most panels do; GNOME
needs the AppIndicator/KStatusNotifierItem extension). Without a tray host the shortcut and
`--quick` still work.

**Window placement.** On macOS and Windows the panel is a floating window above other
applications, centered on the main window's display (or the primary display). X11 uses a floating
window and Wayland compositors with layer-shell a layer surface; GNOME opens a normal window,
which may appear behind a fullscreen application.

## Web

```bash
nix develop -c crates/querymt-gpui/web/build.sh --release
nix develop -c miniserve --spa --index index.html crates/querymt-gpui/dist   # http://localhost:8080
```

- Served by qmtcode itself: `qmtcode --dashboard` embeds this build (the `dashboard` feature of
  `querymt-agent` compiles it); the page connects to its own origin `/acp/ws` automatically.
- `?agent=host:port` points the page at another server. Pages have URLs (`/sessions`,
  `/settings?section=providers`, `/sessions/<agent>/<id>`; the old web UI's), so reload and the
  browser's back and forward work; the server must answer unknown paths with `index.html`
  (`--spa`). `?details=1` opens the first agent's details.
- qmtcode rejects WebSocket upgrades from a different Origin (HTTP 403). Cross-origin testing needs
  the page served from the same origin as qmtcode, or a proxy such as
  `websocat -B 4000000 ws-l:127.0.0.1:8100 ws://127.0.0.1:42069/acp/ws`.
- Agents are stored in `localStorage`.

## Layout

- `src/transport.rs`: WebSocket (native thread + rustls, browser `WebSocket`) and stdio process transport
- `src/rpc.rs`: JSON-RPC 2.0 client
- `src/store.rs`: agents store (configs, persistence, connect/disconnect, capabilities, models, sessions, mesh, launch)
- `src/theme/`: QueryMT design tokens (light/dark) and the bundled colour themes (`catalogue.rs`), the accent rule (`accent.rs`), applied to gpui-component
- `src/ui/`: shell + sidebar (`mod.rs`), `start.rs`, `agents.rs`, shared bits (`kit.rs`)
- `src/main.rs`: shared UI and native/WASM entry points (no library target)
- `build.rs`: downloads and caches the pinned IBM Plex fonts for embedding
- `assets/`: the QueryMT mark and provider icons; `assets/themes/kit/` holds the bundled gpui-kit theme files and `assets/themes/extra/` the six themes converted from Zed by `convert_zed.py` (source, commit and licences in each folder's `NOTICE.md`)

## Dependencies

GPUI Kit is consumed from crates.io without a local fork. Its theme controls the
rounded Linux window frame, shadows, and resize handles; the app owns only its header.
`src/highlight.rs` adapts the standalone syntect highlighting path from gpui-component
0.9.0 for tool output and Markdown fences. The direct `syntect` and `two-face`
dependencies share the component library's backend and features rather than adding
another grammar stack.

The first build downloads five IBM Plex fonts from a pinned upstream commit and
verifies their SHA-256 checksums. Downloads are cached under the OS cache directory
(`~/.cache/querymt-gpui/fonts` on Linux), shared across native/WASM builds and kept
after `cargo clean`. Set `QMT_FONT_CACHE` to use a different cache root, for example
for CI caching or a pre-populated offline build. Subsequent builds use cached files
without network requests. `CARGO_NET_OFFLINE=true` rejects missing or corrupt fonts
rather than downloading them; the first uncached build needs network access.

## Web caveats

- Icons for the web are embedded with `icon_assets!` in `src/main.rs`. Add new icon names there.
- The web build uses stable Rust: gpui-kit's `web-threads` feature (which pulls in `wasm_thread`,
  a nightly-only dependency) is left out in `Cargo.toml`, and the app runs single-threaded.
- The `wasm-bindgen` CLI in the root `flake.nix` and in the CI workflows must match `wasm-bindgen`
  in the workspace `Cargo.lock` (pinned `=0.2.130` here).
