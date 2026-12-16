# Proposal

## Why

QueryMT Desktop builds on `gpui-kit` 0.12.0, which pins a Kit-maintained GPUI snapshot (`gpui-pre` 0.3.15). GPUI Kit 1.0.0 is the first release with a stable API (no breaking changes in 1.x) and moves the default backend to the official GPUI 0.3.0 crates, so staying on 0.12 means staying on a snapshot that is no longer maintained. 1.0 also adds `gpui_kit::driver`, which lets a script or a coding agent click, type and take screenshots in the real running app; today that needs the film harness or a person.

## What Changes

- Upgrade `gpui-kit` from 0.12.0 to 1.0 in one step (crossing 0.13), for the native and the web build. The GPUI under the app becomes the official `gpui` 0.3.0 instead of `gpui-pre` 0.3.15.
- Windows now open asynchronously (a 0.13 change in GPUI itself). The main window at startup, the main window reopened from the tray, a link or the quick panel, and the quick panel itself are opened through a pending request instead of a call that returns the window. A second request made while a window is still opening does not open a second window.
- The quick panel keeps falling back to a normal window when the desktop refuses its preferred window kind (GNOME on Wayland).
- Add a `driver` Cargo feature that forwards to `gpui-kit/driver`, a `cargo d-gpui` alias to run a drivable debug build, and stable ids on the main window's primary controls so a script can address them. Release builds never start the driver.
- The `hot-patch` feature and the film harness move from the `gpui-pre` crates to the official `gpui` and `gpui_platform_apple` 0.3.0 crates.
- Behaviour the upgrade brings with no code of ours, which users will notice:
  - Buttons and toggles show a focus ring only for keyboard focus, not after a click.
  - On macOS, Ctrl-F, Ctrl-B, Ctrl-H and Ctrl-K move and delete inside a focused text field, as in native fields. Ctrl-B therefore no longer toggles the sidebar while a text field is focused on macOS; Cmd-B still does.
  - Pasting several lines into a single-line field turns each line break into a space.
  - Moving focus with Tab, arrows, Home/End or Page Up/Down scrolls the focused control into view.
  - A tooltip closes on any mouse press.
  - Inline images in Markdown sit on the text baseline instead of the middle of the line.
  - Markdown gains footnotes, `<sup>`, `<sub>` and more inline HTML tags.
- No change to config files, ACP payloads, the session core, saved preferences or any public Rust API. Nothing here is **BREAKING** for those contracts.

## Non-goals

- GPUI Fast (the `gpui-fast` backend). Deferred; it needs its own measurement and an audit of render state kept outside entities.
- Adopting other new Kit APIs: `contain_text_selection`, `close_dialog_by_id`, `Field::error`, the `Diff` viewport events, whole-word search, the undo options, `TextView::on_selection_change`. Each is a separate small change.
- Moving the transcript to Kit's `MessageScroller`.
- Re-vendoring the bundled theme files in `assets/themes/kit/`. The `desktop-themes` spec fixes the theme list and requires themes to be shown as authored; the files stay as they are and only have to keep loading.
- Making the quick panel drivable. It opens its window without Kit's `open_window`, to keep its transparent root, and the driver only sees windows opened through Kit.
- Replacing the film harness with the driver. Films need a stepped clock and deterministic frames.
- Replacing the ported Mermaid painter with `limu-gpui`, which may now build against official GPUI.

## Capabilities

### New Capabilities

- `desktop-windows`: how QueryMT Desktop opens its main window and its quick panel window: what happens at startup, when a window is asked for again while it is still opening, and when the desktop refuses a window.
- `desktop-ui-driver`: the developer-only way to drive the running desktop app from a script: when it is available, which windows and controls it reaches, and that shipped builds never offer it.

### Modified Capabilities

None. `desktop-themes` is unchanged: the bundled theme files are not replaced, and the upgrade must leave every requirement there true.

## Impact

- Cargo packages: `querymt-gpui` only. `querymt-agent` is affected through its `dashboard` feature, whose build script compiles `querymt-gpui` for wasm32; no source in it changes.
- Feature flags whose code or dependencies change in `querymt-gpui`: `hot-patch` (now `dep:gpui`), the new `driver`, and the default build.
- Dependencies: `gpui-kit` 0.12.0 → 1.0; `gpui-pre` =0.3.15 (optional) → `gpui` =0.3.0 (optional); `gpui-pre-apple` =0.3.15 (macOS dev-dependency) → `gpui_platform_apple` =0.3.0. `Cargo.lock` changes widely (the whole GPUI family, `taffy` 0.15 → 0.16). The `wasm-bindgen` =0.2.130 pin must still match `flake.nix`. The Dioxus CLI stays at 0.7.10 only if `gpui` 0.3.0 still uses `subsecond` 0.7.10; `scripts/hot-patch.sh` follows whatever it pins.
- Toolchain: Kit states Rust 1.100 as its minimum. `rust-toolchain.toml` is `stable`; the Nix toolchain must be at least that.
- Code in `crates/querymt-gpui`: `src/main.rs` (startup), `src/ui/mod.rs` (`open_main_window`), `src/quick/mod.rs` and `src/quick/panel.rs` (panel and main-window requests), `src/film/mod.rs` (harness), about 50 test call sites in 31 files that open a window, the dialog call sites in `src/ui/mcp_servers.rs`, `src/ui/session_tools.rs` and `src/ui/session_titles.rs`, and `.test_support()` on primary controls.
- Tooling and docs: `.cargo/config.toml` (alias), `.github/workflows/test-gpui.yml` (build the `driver` and `hot-patch` features), `crates/querymt-gpui/scripts/hot-patch.sh`, `web/build.sh` comments, `knowledge/development.md`, `knowledge/ui.md`, the `querymt-dev` skill, the vendored `gpui-kit` and `gpui-kit-design-guides` skills under `.agents/skills/`, and `CHANGELOG.md`.
- Platforms: the Wayland layer-shell fallback, Windows packaging (GPUI 0.3.0 embeds a Windows manifest by default; `build.rs` embeds the icon and version resource) and the Linux film renderer cannot be checked on macOS and need CI or a manual run.
