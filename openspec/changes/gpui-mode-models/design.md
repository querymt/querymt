# Design

All paths are relative to `crates/querymt-gpui`.

## Context

See proposal.md for the motivation. What exists before this change:

- **Preferences** (`src/store.rs` `Prefs`): `launch_models: agent -> selection key` (the model for new sessions), `recent_models: agent -> keys` (five picks, newest first, written by `remember_model` on Start, setup and session picks), `launch_mode` (`Prefs::mode()`: `build`, `plan` or `review`, from `LAUNCH_MODES`). Selection keys carry the mesh node (`model_key`, `find_model`, `find_model_exact`).
- **Launch model**: `AgentsStore::launch_model(agent)` reads `launch_models`, else the first catalog model. Readers: `QmtApp::model_picker_button` (`src/ui/start.rs`), `QmtApp::header_slot` (`src/ui/chrome.rs`), `ModelPicker::selected_key` (`src/ui/model_picker.rs`), `QuickPanel::model_label` (`src/quick/panel.rs`), `AgentsStore::launch`. The quick panel keeps its pick in `Picks::model` (`src/quick/mod.rs`).
- **Session mode**: `SessionPane::cycle_session_mode` (`src/ui/session_view.rs`) and the mode menu call `AgentsStore::set_session_option`, which calls `OpenSession::set_option` (`src/session/open.rs`). That sends `session/set_config_option` (or `session/set_mode`), marks the option in `SessionView::pending_options` and applies the response's `configOptions`. `cycle_session_mode` refuses while the mode option is pending. Mode changes from elsewhere arrive through `SessionView::apply_config` and `current_mode_update`.
- **The agent's mode bindings** (`crates/agent-runtime`, unchanged): the agent keeps a per-session mode -> model map (`SessionControlState::mode_models`, table `session_mode_model_bindings`), seeded with the session's creation model for every mode. On every committed mode change it moves the session to the new mode's binding and reports it (DEV-8).
- **Picker** (`src/ui/model_picker.rs` `ModelPicker`): `Target::Session(entity)` or `Target::Launch { agent }`; a "Recent" group hidden while searching, then provider groups; `cursor: Option<usize>`; `open` scrolls to item 0; hover and keyboard rows share one fill.
- **Search**: `search::rank_tiered` (`src/search.rs`) returns `(index, score)`.

**First implementation and this revision.** The first implementation (commit `bd23ee01c`) kept five-model lists per mode, recorded launches and prompts, ranked search by recency bonuses, named other modes in the recent group and had a setting to turn the switch off. It let a model the agent chose become a mode's default, and it gave scenarios two possible outcomes because the agent moves the model too. This revision replaces it with the design below: one model per mode, set only by picks, and the app always deciding a session's model after a mode change it asked for. The picker's highlight work (D5) and the flat search list stay. The unticked tasks in tasks.md carry the rework, including removing what is no longer specified.

## Goals / Non-Goals

**Goals:**

- One rule for a mode's model: the model last picked in it.
- After a mode change the app asks for, one outcome: the session is on the app's target, whatever the agent did.
- Nothing is learned from use: no recording of launches or prompts, no ranking by use.

**Non-Goals:**

- Remembering a session's per-mode model across restarts.
- Changing or relying on the agent's own mode bindings.
- A setting to turn the switch off.
- Changing `search::rank_tiered` for other pickers.

## Decisions

### D1. Preferences: one new map

```rust
/// Agent id -> mode id -> selection key of the model last picked in that mode.
#[serde(default)]
pub mode_picks: HashMap<String, HashMap<String, String>>,
```

- `recent_models` keeps its meaning (five picks per agent, newest first), now written by every pick (D2).
- `launch_models` keeps its meaning (the model for new sessions), written by picks for new sessions; it is the fallback for a mode without a model and what setup's Model check (`src/store/setup.rs`) reads, unchanged.
- The mode id is whatever the agent calls the mode (`SessionView::mode`, `Prefs::mode()`).
- The first implementation's keys `mode_models` (lists) and `mode_switches_model` are removed. They were never released; serde ignores them in an existing file. A new name is needed because `load_persisted` drops the whole file when a key has the wrong type, so `mode_models` cannot change type.

*Alternative:* a list of `{key, mode, time}` records ranked by use. Rejected: it turns stray use into defaults and needs tuning.

### D2. One pick function

`AgentsStore::note_pick(agent, mode: Option<&str>, key)` moves `key` to the front of `recent_models[agent]` (five at most) and, when a mode is given, sets `mode_picks[agent][mode] = key`, then saves. Callers:

| Pick | Caller | Mode |
|---|---|---|
| For new sessions | `AgentsStore::choose_launch_model(agent, mode, key)`, which also writes `launch_models` | the launch mode (Start, setup: `Prefs::mode()`; quick panel: `QuickPanel::mode_now`) |
| In a session | `AgentsStore::set_session_option` for `model` | `SessionView::mode` (no mode change can be unconfirmed then, D7) |
| Quick panel Shift+click | as above, by where it is made | as above |

Nothing else calls it: `launch`, `send_prompt`, opening a session, the switch after a mode change (D7) and delegate picks write no preference. `delete_config` removes `mode_picks[agent]`.

### D3. Reading

- `mode_pick(agent, mode) -> Option<&Model>`: `mode_picks[agent][mode]` resolved with `find_model_exact` (a model whose machine is gone is absent, never replaced by the same model on another machine).
- `launch_model(agent, mode) -> Option<&Model>`: `mode_pick`, else `launch_models[agent]` (with `find_model`'s bare-id fallback, as before), else the first catalog model. `model_to_launch(agent, mode, choice)` keeps an explicit choice first.
- `recent_models(agent) -> Vec<&Model>`: `recent_models[agent]` resolved in the catalog, as before the change.

### D4. The picker

`Target::Launch { agent, mode: Option<String> }`; the mode is used only to resolve the current model (`launch_model(agent, mode)`). `QmtApp::picker_target` passes `Prefs::mode()` on Start and setup, `None` while a delegate route is picked; `QuickPanel::open_model_picker` passes `mode_now`.

`ModelPicker::sections`, with no search:

1. current: `selected_key` resolved in the catalog, if any;
2. `self.recent` (the delegate's override) when set, else `recent_models(agent)`;
3. de-duplicate by key, take five, heading "Recent";
4. provider groups as before, without the keys taken.

### D5. Highlight by model key (kept from the first implementation)

`cursor: Option<String>` (a selection key). `cursor_at` resolves it in `pickable()`; when it is `None` or no longer listed it returns the default: with a search, 0; else the first "Recent" row whose key is not `selected_key`; else the row of `selected_key`; else 0. `rows()` pins the key of the row it highlights, so a later list change leaves the highlight on that model; when the key stops resolving it sets `reveal_cursor`. `open`, `clear_query` and `restart_highlight` reset it.

Mouse: `model_row` gets `on_mouse_move` (not `on_hover`, which fires when rows scroll under a resting pointer) that sets `cursor`; the `.hover()` fill is removed.

Opening: `open` and `clear_query` set `reveal_cursor` instead of scrolling to item 0; the next `rows()` scrolls to the default row. Hosts that draw `rows()` in their own scroller (setup, delegate dialog) get this through `scroll_handle()`.

`rows()` resolves the highlight while drawing; it is the one place that knows the drawn rows.

### D6. Flat search by match quality

With a search, `sections` returns one section without a heading, ordered by `rank_tiered`'s score with a stable sort (ties keep catalog order). `model_row` shows the provider (with `kit::provider_icon`) in the row's right column, where the node already is. No recency term: the first implementation's `MODE_BONUS`, `OTHER_MODE_BONUS` and `recent_keys` are removed.

### D7. A session follows its mode

```mermaid
sequenceDiagram
    participant U as User (Tab, mode menu)
    participant S as AgentsStore
    participant O as OpenSession
    participant A as Agent
    U->>S: set_session_option(mode option, "plan")
    S->>O: leave_mode(intended model key)
    S->>O: set_option(mode, "plan", follow = true)
    O->>A: session/set_config_option (or session/set_mode)
    Note over A: moves the session to its own binding for "plan"
    A-->>O: ok (configOptions carry the agent's model)
    O-->>S: OpenSessionEvent::ModeChanged { mode: "plan", before }
    S->>S: target = O.mode_model("plan") or mode_pick(agent, "plan") or before
    alt target offered, and differs from the reported model or a model change is pending
        S->>O: set_option(model, target)
        O->>A: session/set_config_option model
    end
```

- **Intended model.** `OpenSession` keeps the key of the last model change asked for while it is unconfirmed or waiting (D8); the session's intended model is that key, else `session_model_key`. `leave_mode` writes it under the current mode in `OpenSession::mode_models` (mode id -> key, in memory) whether or not a model change is pending, and it travels in `ModeChanged { mode, before }` as the last fallback. A confirmed model change also writes its key under the mode current at confirmation, unless a mode change is unconfirmed then (the shown mode may already be its destination, whose memory the follow still reads; the mode left was written by `leave_mode`).
- **Event.** `OpenSession::set_option` emits `ModeChanged` only in the success branch of a mode change sent with `follow = true`. Changes from `apply_config`, `current_mode_update` or a load never emit it.
- **Target.** `AgentsStore::follow_mode` returns when `SessionView::mode` is no longer that mode or the session has no connection. It takes the first of the session's memory for the mode, `mode_pick`, and `before` that resolves in the catalog. It sends the target unless the agent reports the session on it and no model change is pending. The switch writes no preference.
- **No pick while the mode is unconfirmed.** The session's model control (the composer's model pill, the quick panel's header label and Shift+click) is busy while `pending_options` holds the mode option id, as `cycle_session_mode` already refuses a second mode change. So a pick always belongs to the confirmed mode (D2), and a pick is never overridden by the switch of a mode change asked for before it.

*Alternatives:* sending the mode and the model together would change the model even when the mode change fails. Relying on the agent's bindings would make the outcome depend on its seeding (the creation model in every mode) and on other clients. Dropping the per-session memory breaks the round trip, since another session's pick would change what Tab, Tab, Tab returns to. All rejected.

### D8. Model changes are serialized

`OpenSession` gains `model_wanted: Option<WantedModel>` (selection key, catalog entry). `set_option` for `model`:

- no model change pending: send it;
- one pending: store it in `model_wanted`, replacing any earlier one, and return;
- on any completion of a model change (success or error): take `model_wanted` and send it if it differs from the model now current.

Picks and switches share this path, so the last request wins. `SessionView::pending_options` keeps `model` set until nothing waits. The first implementation's mode check on a waiting change (`WantedModel::mode`) is removed: with picks blocked during a mode change (D7), a waiting change is always the one to end on.

### D9. Launch surfaces

- Start page: `model_picker_button` and `header_slot` call `launch_model(agent, prefs.mode())`; `on_model_picked` calls `choose_launch_model(agent, prefs.mode(), key)`.
- Setup: `choose_launch_model` with `Prefs::mode()`; the Model check keeps reading `launch_models`.
- Quick panel: no `Picks::model`. `model_label`, the launch request and the picker's `selected` override use `launch_model(agent, mode_now)`; a pick before the first prompt calls `choose_launch_model(agent, mode_now, key)`.
- `AgentsStore::launch` resolves `model_to_launch(agent, &mode, request.model)` and writes no preference.

### D10. Shift+click in the quick panel

`QuickPanel::swap_model` picks the first of `recent_models(agent)` whose key is not the current one: before the first prompt through `choose_launch_model`, in a conversation through `set_session_option(session, "model", key)`. It returns early while `pending_options` holds `model` or the mode option id. The click handlers of `quick-model` and `quick-run-model` branch on `window.modifiers().shift`; the tooltips gain "Shift+click: previous model".

## Risks / Trade-offs

- [A stray Tab changes the model] → Tab back restores it (D7 memory) and costs nothing unless a prompt was sent in between.
- [The agent moves the model on every mode change (DEV-8)] → The session shows the agent's binding briefly, then the app's target; one extra model request when they differ. The app's tests use a fake RPC that moves the model on a mode change the way the agent does, so both paths are covered.
- [The next prompt after a switch has no prompt cache] → Stated in the proposal. Accepted by the user.
- [A model change during a running turn] → Checked by hand against a local agent (task 5.5): the running turn keeps its model, the next turn uses the new one.
- [The model control is busy for one round trip after a mode change] → The same as the mode control today; the window is the agent's response time.
- [Per-session memory is lost on restart] → The session then follows the modes' picks.
- [Delegate dialog rows start with the delegate's route] → The same rule as every other host; the dialog's own recent list and storage are unchanged.

## Migration Plan

No data migration. `mode_picks` starts empty, so on first run every mode starts on `launch_models[agent]` and "Recent" shows `recent_models[agent]`, both as before the change. The first implementation's unreleased keys are ignored and dropped on the next save.
