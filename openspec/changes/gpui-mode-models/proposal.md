# Proposal

## Why

In QueryMT Desktop (querymt-gpui), models and modes do not know about each other, and the model picker's "Recent" group does not help switching:

- There is one launch model per agent and one list of five recent models per agent. People plan and review with a different model than they build with, so every Tab to another mode is followed by opening the picker and searching.
- "Recent" only records explicit picks in the main window. A pick in the quick panel, a session's launch and the models actually used are not recorded, and the group disappears while searching.
- The picker opens scrolled to the top with the keyboard on the current model, which may be far down and out of view; Enter then picks a row the user cannot see.
- The keyboard position is a row number. When the list changes while the picker is open (the refresh button, a mesh node joining, model details arriving), the same number points at another model and Enter picks it.
- The row under the mouse and the row under the keyboard look alike and are different rows, so two rows appear highlighted.
- While searching, every match of the best-matching provider is listed before any match of another provider, so the second-best match can be a dozen rows down.

## What Changes

- **Each mode remembers its models.** Per agent and mode, the app keeps the five most recently used models, newest first. A model counts as used in a mode when the user picks it there (Start page, setup, a session, the quick panel), starts a session in that mode, or sends a prompt in that mode. Opening a session records nothing.
- **New sessions follow the mode.** On the Start page and in the quick panel, the model shown and launched is the mode's most recent model. Changing the launch mode changes the model shown. A mode without history uses the model chosen for new sessions so far.
- **A session's model follows the mode.** When the user changes a session's mode in the app, the session switches to the model it last had in that mode, else to the mode's most recent model, else the app sends no model change. Cycling through the modes and back returns to the same model. A mode change made by the agent or another client does not make the app switch the model. The agent may itself move the session to its own model for the new mode; the app shows that model and does not undo it.
- **Setting.** Settings gets "Switch model with the mode" (on by default). Off, the app does not change a session's model when its mode changes (the agent may still move it to its own model for that mode); the picker still orders by mode.
- **"Recent in ‹Mode›".** The picker's recent group lists the current model first, then the mode's models, then models recently used in other modes (each naming that mode), five rows at most. The highlight starts on the first row that is not the current model, so Cmd/Ctrl+M, Enter swaps to the previous model.
- **Search is one flat list.** While searching, matches are listed best first without provider groups, each row naming its provider and node. Recently used models rank above equally good matches, the current mode's first.
- **Picker fixes.** The highlight belongs to a model, not a row number, and survives list changes; moving the mouse over a row moves the highlight; the highlighted row is scrolled into view when the picker opens.
- **Quick panel.** A pick before the first prompt is the mode's model from then on, and the model label follows the mode. Shift+click on the model label swaps to the mode's previous model without opening the picker.
- **BREAKING** (behaviour, querymt-gpui only):
  - Changing a session's mode can change its model.
  - A model used in a session, or picked in the quick panel, becomes the default for new sessions in that mode. Until now only a pick on the Start page or in setup changed that default, and the quick panel's pick was the panel's own.

## Non-goals

- No per-mode reasoning effort. The reasoning effort stays one launch setting and one session option.
- No favourites or pinned models, no way to remove a model from the recent list, no number keys for recent rows.
- No change to the delegate dialog's own recent models, which stay per delegate and without a mode.
- No recording of the models of sessions that are merely opened, and none for prompts sent by other clients, by automations or by delegates.
- No model switch by the app when the mode changes outside the app (the agent, the CLI, another window's client).
- No change to the agent's own per-session mode bindings (`session_mode_model_bindings`), which move a session to the agent's model for the new mode on a mode change; the app accepts them.
- No change to catalog rows that stand for all of a provider's models (`provider/*`, from `crates/agent-runtime/src/model_registry.rs`), nor to custom models whose catalog id differs from the session's model id. Both need an agent-side answer first.
- No agent, ACP or config change: the app uses the existing `session/set_config_option` and `session/set_mode` requests.

## Capabilities

### New Capabilities

- `mode-models`: how the app remembers which models are used in which agent mode, and how the model of a new session and of an open session follows the mode.

### Modified Capabilities

- `model-picker`: the highlight (where it starts, the mouse, list changes), the recent group (per mode, current model first), searching (flat list, recent models first among equals), and what a pick changes (the mode's model).
- `quick-panel` (introduced by `add-quick-session-panel`, not yet archived): the model of the next quick chat follows the mode, and Shift+click swaps models. Added as new requirements, as `quick-picker-progress` and `quick-panel-status-and-keys` do. Two sentences of that change's own requirements ("Start a quick chat", "Change the model from the panel") say a panel pick leaves the model of sessions started elsewhere unchanged; this change contradicts them and amends them (task 6.2).

## Impact

- Package: `querymt-gpui` only (native and `wasm32-unknown-unknown`); the quick panel is native only. No feature flag changes. Code: `src/store.rs` (preferences, recording, launch model), `src/session/open.rs` (per-session mode memory, serialized model changes, a new event), `src/ui/model_picker.rs`, `src/ui/start.rs`, `src/ui/chrome.rs`, `src/ui/setup.rs`, `src/ui/settings.rs`, `src/quick/panel.rs`, `src/quick/mod.rs`, `knowledge/ui.md`, `knowledge/quick-panel.md`.
- Preferences file (the app's own JSON preferences, not agent config): two new keys, `mode_models` and `mode_switches_model`. Existing keys keep their meaning; `recent_models` and `launch_models` stay and are still written, so an older build reading the file behaves as before. No migration.
- No change to public Rust API, agent TOML/JSON config, hooks, middleware, ACP or provider wire shapes, the Extism plugin contract, the session DB schema, Python bindings or typeshare types.
- Cost note for users: a session that changes model sends its next prompt without the previous model's prompt cache. A mode change that is undone before a prompt is sent costs nothing.
- querymt-desktop follow-up: none required. Report that querymt-gpui now keeps models per mode, in case the Svelte app wants the same.
- Depends on `add-quick-session-panel` for the `quick-panel` capability; archive after it. Independent of `gpui-palette-quick-open`.
