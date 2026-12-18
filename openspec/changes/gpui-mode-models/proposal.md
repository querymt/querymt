# Proposal

## Why

In QueryMT Desktop (querymt-gpui), models and modes do not know about each other, and the model picker does not help switching:

- There is one launch model per agent. People plan and review with a different model than they build with, so every Tab to another mode is followed by opening the picker and searching.
- "Recent" only records picks in the main window; a pick in the quick panel is the panel's own and is not recorded.
- The picker opens scrolled to the top with the keyboard on the current model, which may be far down and out of view; Enter then picks a row the user cannot see.
- The keyboard position is a row number. When the list changes while the picker is open (the refresh button, a mesh node joining, model details arriving), the same number points at another model and Enter picks it.
- The row under the mouse and the row under the keyboard look alike and are different rows, so two rows appear highlighted.
- While searching, every match of the best-matching provider is listed before any match of another provider, so the second-best match can be a dozen rows down.

## What Changes

- **Each mode has a model: the one last picked in it.** Per agent and mode, the app remembers the model the user last picked while that mode was current, anywhere (Start page, setup, a session, the quick panel). Only an explicit pick sets it; starting a session, sending a prompt or opening a session sets nothing.
- **New sessions start on the mode's model.** On the Start page and in the quick panel, the model shown and launched is the launch mode's model, else the model chosen for new sessions so far, as today. Changing the launch mode changes the model shown.
- **A session's model follows its mode.** When the user changes a session's mode in the app, the session goes to the model it last had in the new mode, else to the mode's model, else it keeps the model it had. The app decides the model; whatever model the agent moves the session to on a mode change, the session ends on the app's choice. Cycling through the modes and back returns to the same model. Mode changes made elsewhere (the agent, another client) do not make the app change the model.
- **Recent.** One list per agent, as today: the five models last picked, now from every surface including the quick panel. The picker's "Recent" group shows the current model first, then those picks. The highlight starts on the first row that is not the current model, so Cmd/Ctrl+M, Enter swaps to the previous model.
- **Search is one flat list.** While searching, matches are listed best first, by match quality only, without provider groups, each row naming its provider and node.
- **Picker fixes.** The highlight belongs to a model, not a row number, and survives list changes; moving the mouse over a row moves the highlight; the highlighted row is scrolled into view when the picker opens.
- **Quick panel.** A pick before the first prompt is the mode's model, and the model label follows the mode. Shift+click on the model label swaps to the previous recent model without opening the picker.
- **BREAKING** (behaviour, querymt-gpui only):
  - Changing a session's mode can change its model.
  - A model picked in a session or in the quick panel becomes the model of new sessions in that mode. Until now only a pick on the Start page or in setup changed the model of new sessions, and the quick panel's pick was the panel's own.

## Non-goals

- No usage statistics: launches and prompts are not recorded, and nothing is ranked by use.
- No setting to turn the model switch off. A mode in which nothing was picked keeps the session's model.
- No per-mode reasoning effort. The reasoning effort stays one launch setting and one session option.
- No favourites or pinned models, no per-mode recent lists, no way to remove a model from the recent list, no number keys for recent rows.
- No change to the delegate dialog's own recent models, which stay per delegate and without a mode.
- No model switch by the app when the mode changes outside the app (the agent, the CLI, another window's client).
- No agent, ACP or config change. The agent's own per-session mode bindings (`session_mode_model_bindings`) stay as they are; the app does not rely on them and overrides the model they move a session to after a mode change it asked for.
- No change to catalog rows that stand for all of a provider's models (`provider/*`, from `crates/agent-providers/src/model_registry.rs`), nor to custom models whose catalog id differs from the session's model id.

## Capabilities

### New Capabilities

- `mode-models`: which model each agent mode has, and how the model of a new session and of an open session follows the mode.

### Modified Capabilities

- `model-picker`: the highlight (where it starts, the mouse, list changes), the "Recent" group (current model first), searching (flat list by match quality), and what a pick changes (the mode's model).
- `quick-panel` (introduced by `add-quick-session-panel`, not yet archived): the model of the next quick chat follows the mode, and Shift+click swaps models. Added as new requirements, as `quick-picker-progress` and `quick-panel-status-and-keys` do. Two sentences of that change's own requirements ("Start a quick chat", "Change the model from the panel") said a panel pick leaves the model of sessions started elsewhere unchanged; they are amended (task 6.2).

## Impact

- Package: `querymt-gpui` only (native and `wasm32-unknown-unknown`); the quick panel is native only. No feature flag changes. Code: `src/store.rs` (preferences, picks, launch model), `src/session/open.rs` (per-session mode memory, serialized model changes, the mode-change event), `src/ui/model_picker.rs`, `src/ui/start.rs`, `src/ui/chrome.rs`, `src/ui/setup.rs`, `src/quick/panel.rs`, `src/quick/mod.rs`, `knowledge/ui.md`, `knowledge/quick-panel.md`.
- Preferences file (the app's own JSON preferences, not agent config): one new key, `mode_picks`. `recent_models` and `launch_models` keep their meaning. No migration and no compatibility layer; an older build ignores the new key.
- No change to public Rust API, agent TOML/JSON config, hooks, middleware, ACP or provider wire shapes, the Extism plugin contract, the session DB schema, Python bindings or typeshare types.
- Cost note for users: a session that changes model sends its next prompt without the previous model's prompt cache. A mode change that is undone before a prompt is sent costs nothing.
- querymt-desktop follow-up: none required. Report that querymt-gpui now keeps a model per mode, in case the Svelte app wants the same.
- Depends on `add-quick-session-panel` for the `quick-panel` capability; archive after it. Independent of `gpui-palette-quick-open`.
