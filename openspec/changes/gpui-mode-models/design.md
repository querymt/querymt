# Design

All paths are relative to `crates/querymt-gpui`.

## Context

See proposal.md for the motivation. What exists today:

- **Preferences** (`src/store.rs` `Prefs`): `launch_models: agent -> selection key` (one launch model per agent), `recent_models: agent -> keys` (five, newest first), `launch_mode` (`Prefs::mode()`: `build`, `plan` or `review`, from `LAUNCH_MODES`). Selection keys carry the mesh node (`model_key`, `find_model`).
- **Launch model**: `AgentsStore::launch_model(agent)` reads `launch_models`, else the first catalog model. `AgentsStore::model_to_launch(agent, choice)` prefers an explicit choice. Readers: `QmtApp::model_picker_button` (`src/ui/start.rs`), `QmtApp::header_slot` (`src/ui/chrome.rs`), `ModelPicker::selected_key` (`src/ui/model_picker.rs`), `QuickPanel::model_label` (`src/quick/panel.rs`), `AgentsStore::launch`.
- **Recording**: `AgentsStore::remember_model` is called by `set_launch_model` (Start page and setup picks) and by `set_session_option` for `model` (session picks). The quick panel keeps its pick in `Picks::model` (`src/quick/mod.rs`) and records nothing; `AgentsStore::launch` and `AgentsStore::send_prompt` record nothing.
- **Session mode**: `SessionPane::cycle_session_mode` (`src/ui/session_view.rs`) and the mode menu call `SessionPane::set_option`, which calls `AgentsStore::set_session_option`, which calls `OpenSession::set_option` (`src/session/open.rs`). That sends `session/set_config_option` (or `session/set_mode` for an agent without a mode option), marks the option in `SessionView::pending_options`, and applies the response. `cycle_session_mode` refuses while the mode option is pending. Nothing in the app links a mode change to the model. Mode changes from elsewhere arrive through `SessionView::apply_config` and `current_mode_update`.
- **The agent's mode bindings** (`crates/agent-runtime`, unchanged by this change): the agent keeps a per-session mode -> model map (`SessionControlState::mode_models`, table `session_mode_model_bindings`). It binds the session's creation model (the profile's starting model) to every mode, rebinds the active mode on a model change, and on every committed mode change (`session/set_mode` and `session/set_config_option` `mode` alike) moves the session to the new mode's binding and reports it (`provider_changed`, a config snapshot). Found by task 5.5 (DEV-8).
- **Model changes** have no guard: a second `set_option("model", …)` goes out while the first is pending.
- **Picker** (`src/ui/model_picker.rs` `ModelPicker`): `Target::Session(entity)` or `Target::Launch { agent }`; `sections` builds "Recent" (hidden while searching) and provider groups, removing recent models from the provider groups; `cursor: Option<usize>` indexes `pickable()` and is reset only by `InputEvent::Change`; `cursor_at` falls back to the chosen model; `open` and `clear_query` scroll to item 0; `model_row` paints the hover and the keyboard row with the same fill. Hosts: the main window's modal, setup and the delegate dialog (rows only, own scroller; the delegate passes `set_overrides(recent, selected)`), and the quick panel's sheet.
- **Search**: `search::rank_tiered` (`src/search.rs`) returns `(index, score)`, summing a `frizbee` score per word, halved for secondary fields.

## Goals / Non-Goals

**Goals:**

- One concept, "the mode's models", drives the recent group, the launch model and the model a session switches to.
- No preference is reinterpreted: old files work and an older build can read a newer file.
- A mode change can never leave a session on a model nobody asked for last.

**Non-Goals:**

- Remembering a session's per-mode model across restarts.
- Changing the agent's own mode bindings. The agent may move the session to its own model for the new mode on any mode change; the app accepts that (D7) and only sends a model change of its own when it has a target.
- Changing `search::rank_tiered` for other pickers.

## Decisions

### D1. Preferences: one new map, the old keys stay

```rust
/// Agent id -> mode id -> model selection keys, most recently used first.
#[serde(default)]
pub mode_models: HashMap<String, HashMap<String, Vec<String>>>,
/// Changing a session's mode switches its model; `None` means on.
#[serde(default)]
pub mode_switches_model: Option<bool>,
```

- `recent_models` stays the agent-wide list and is still updated on every recorded use. It is the source of "models recently used in other modes" (its order is true recency across modes, which merging per-mode lists could not give) and of everything a mode-less host needs.
- `launch_models` stays "the model last chosen for new sessions": written by a pick for a new session (Start page, setup, quick panel), read as the fallback for a mode without history and by setup's Model check (`src/store/setup.rs`), which is unchanged.
- The mode id is whatever the agent calls the mode (`SessionView::mode`, `Prefs::mode()`), so profile-defined modes work without a table.

*Alternative:* one list of `{key, mode, time}` records. It needs a migration and a pruning policy, and an older build could not read it. Rejected.

### D2. One recording function

`AgentsStore::note_model_use(agent, mode: Option<&str>, key)` moves `key` to the front of `mode_models[agent][mode]` (when a mode is given) and of `recent_models[agent]`, truncates both to five, and saves only when either list changed. It replaces `remember_model`. Callers:

| Event | Caller | Mode |
|---|---|---|
| Pick for a new session | `AgentsStore::choose_launch_model(agent, mode, key)`, the renamed `set_launch_model`, which also writes `launch_models` | the launch mode (Start, setup: `Prefs::mode()`; quick panel: `QuickPanel::mode_now`) |
| Pick in a session | `AgentsStore::set_session_option` for `model` | `SessionView::mode` |
| Launch | `AgentsStore::launch`, after the session is adopted | the request's mode |
| Prompt sent | `AgentsStore::send_prompt` | `SessionView::mode`, model from `session_model_key` |
| Model switch after a mode change (D5) | none | records nothing |

`send_prompt` runs on every prompt, so the "save only when changed" rule matters: sending again on the mode's front model writes nothing.

`AgentsStore::delete_config` also removes `mode_models[agent]`.

### D3. Reading the mode's models

- Mode lists hold selection keys and resolve exactly (`find_model_exact`): a recorded model whose machine is gone is skipped, never replaced by the same model on another machine. Only `recent_models` and `launch_models`, which older builds wrote with bare ids, resolve with `find_model`'s bare-id fallback.
- `mode_model(agent, mode) -> Option<&Model>`: the first key of `mode_models[agent][mode]` that resolves in the catalog. No fallback.
- `launch_model(agent, mode) -> Option<&Model>`: `mode_model`, else `launch_models[agent]`, else the first catalog model. `model_to_launch(agent, mode, choice)` keeps its explicit choice first (automations and tests pass one).
- `model_history(agent, mode)` is the one reader: the mode's list, then the others: `recent_models[agent]` (true recency across modes, and the only list of older preferences), then what the other modes' lists still hold (in `LAUNCH_MODES` order, then by name), resolved in the catalog and de-duplicated by key. The other modes' lists are needed because the agent-wide list keeps five entries: a model a mode still lists may have left it, and the picker spec offers "models recently used in other modes". Each other row names the first other mode, in that order, whose list contains it.
- `mode_recent_models(agent, mode: Option<&str>) -> Vec<(&Model, Option<&str>)>`: `model_history` flattened, uncapped (the picker caps the group, after putting the current model first, so no recent row is lost to a double cap); without a mode no row names one. `recent_keys(agent, mode)` is the same history as keys, for the search bonus, so a model offered as another mode's recent row also ranks as one.

All existing callers of `launch_model` pass the launch mode; the compiler finds them.

### D4. The picker knows the mode

`Target::Launch { agent, mode: Option<String> }`; `Target::mode(cx)` returns it, or `SessionView::mode` for a session. `QmtApp::picker_target` passes `Prefs::mode()` on Start and setup, and `None` while a delegate route is being picked. `QuickPanel::open_model_picker` passes `mode_now`.

`ModelPicker::sections`, with no search:

1. current: `selected_key` resolved in the catalog, if any;
2. `self.recent` (the delegate's override) when set, else `mode_recent_models(agent, mode)`;
3. take five after de-duplicating by key; heading `Recent in <mode label>` when the target has a mode (label from the session's `mode_option` choices, else `LAUNCH_MODES`, else the id), `Recent` otherwise;
4. provider groups as today, without the keys taken.

The other-mode name is drawn in `model_row` as a dim word with `kit::mode_tone`, next to the node name.

### D5. Highlight by model key

`cursor: Option<usize>` becomes `cursor: Option<String>` (a selection key). `cursor_at` resolves it in `pickable()`; when it is `None` or no longer listed it returns the default:

- with a search: 0;
- else the first row of the recent group whose key is not `selected_key`;
- else the row of `selected_key`;
- else 0.

`move_cursor` stores the key of the row moved to. `rows()` builds the groups once per frame and derives the pickable rows and the cursor from that copy, then pins the key of the row it draws the highlight on (the default included), so a later change of the list leaves the highlight on that model, and a model that disappeared and returns does not take it back. `open`, `clear_query` and `restart_highlight` (setup, when it opens) reset it. When the stored key no longer resolves, `rows()` sets `reveal_cursor`, so the row the highlight returns to is scrolled into view. A model is listed once (D4.4), so a key identifies one row.

Mouse: `model_row` gets `on_mouse_move` (not `on_hover`, which fires when rows scroll under a resting pointer) that sets `cursor` to the row's key and notifies when it differs. The `.hover()` fill is removed, so the keyboard fill is the only highlight.

Opening: `open` and `clear_query` stop calling `scroll_to_item(0)` unconditionally. A flag `reveal_cursor` is set instead; the next `rows()` scrolls to the default row with the existing `reveal_row`/`scroll_to_item` logic of `move_cursor`, or to item 0 when the default row is the first model. Hosts that draw `rows()` in their own scroller (setup, delegate dialog) get the same behaviour through `scroll_handle()`.

### D6. Flat search with a recency bonus

With a search, `sections` returns one section without a heading. `rows()` skips the heading for it, and `model_row` shows the provider (with `kit::provider_icon`) in the row's right column, where the node already is.

Ranking: `rank_tiered` as today, then each score is scaled before the final stable sort:

- current mode's recent models: `score * (100 + B1 - position) / 100`;
- other recent models: `score * (100 + B2) / 100`;

with `B1 = 10`, `B2 = 5` as the final values (task 3.5; the position step is 1, not 2, so the current mode's bonus, 10 down to 6, always exceeds another mode's). The bonus is proportional because `frizbee` scores grow with the length of the match, so a scattered match (a much lower score) cannot overtake a contiguous one on the bonus alone. Task 3.5 fixed the constants against the three ranking scenarios of the spec and the existing `model_search_cases` table: `gpt5` scores 75 on `gpt-5` and 67 on `gemini-pro-t5`, so `B1 = 15` let the loose recent match overtake; `B1` must stay below 12. The scaling lives in `ModelPicker`, not in `search.rs`.

### D7. A session follows its mode

```mermaid
sequenceDiagram
    participant U as User (Tab, mode menu)
    participant S as AgentsStore
    participant O as OpenSession
    participant A as Agent
    U->>S: set_session_option(mode option, "plan")
    S->>O: remember mode_models["build"] = current model key
    S->>O: set_option(mode, "plan", follow = true)
    O->>A: session/set_config_option (or session/set_mode)
    Note over A: moves the session to its own binding for "plan"
    A-->>O: ok (configOptions carry the agent's model)
    O-->>S: OpenSessionEvent::ModeChanged { mode: "plan" }
    S->>S: target = O.mode_models["plan"] or mode_model(agent, "plan")
    alt setting on, target offered and differs from the current model
        S->>O: set_model(target, record = false)
        O->>A: session/set_config_option model
    end
```

- `OpenSession` gains `mode_models: HashMap<String, String>` (mode id -> selection key), in memory, private to it (`mode_model`, `leave_mode`). `AgentsStore::set_session_option` recognises the mode option (`config_id` empty, or equal to `SessionView::mode_option().id`) and, before sending, calls `leave_mode` with the session's current key (`session_model_key`); with a model change pending the session is on no settled model and nothing is written. `OpenSession::set_option` writes the key under the mode the model change was asked in when the agent confirms it, never for a request, so a refused model is never remembered and the memory follows confirmed picks and switches.
- `OpenSession::set_option` gets a `follow` flag and, in its success branch only, emits the new `OpenSessionEvent::ModeChanged { mode }`. Changes that arrive by `apply_config`, `current_mode_update` or a load never emit it, which is the rule "the app does not switch the model on mode changes from elsewhere" (the agent may still move the model itself).
- `AgentsStore::on_session_event` handles `ModeChanged`: it returns when `Prefs::mode_switches_model` is `Some(false)`, when `SessionView::mode` is no longer that mode, or when the session has no connection. It resolves the target as in the diagram, skipping keys `find_model` cannot resolve, and returns when the target equals `session_model_key` and no model change is pending. While one is pending, the target goes through `apply_session_model` even when it equals the confirmed model, so it supersedes the pending and the waiting change (D8 sends it only if the session does not end on it anyway).
- The agent's bindings (Context) are accepted, not fought. The app compares its target with the model the agent reports after the mode change (`OpenSession::set_option` applies the response's `configOptions` through `SessionView::apply_config`), so with a target it sends a model change unless the agent already put the session on it, and the session ends on the target after a short window on the agent's binding. With no target, with the setting off, and for mode changes from elsewhere it sends nothing, and the session shows the agent's model for the new mode (the model last set in that mode in the session, else the profile's starting model).
- The switch goes through a shared internal `apply_session_model(session, model, record)`; a pick passes `record = true` (D2), the switch `false`. A switch that only restores the session's own model must not reorder the mode's list.

*Alternatives:* sending the mode and the model together would change the model even when the mode change fails. Using only the global list (no per-session memory) breaks the round trip: another session's use would change what Tab, Tab, Tab returns to. Both rejected.

### D8. Model changes are serialized

`OpenSession` gains `model_wanted: Option<WantedModel>` (selection key, catalog entry and the session's mode when it was asked for). `set_option` for `model`:

- no model change pending: send, as today;
- one pending: store it in `model_wanted` (replacing any earlier one) and return;
- on any completion of a model change (success or error): take `model_wanted`; drop it when the session has left the mode it was asked in (so a mode-follow target or a pick never lands in a mode without a target of its own); else send it if it differs from the model now current.

Picks and switches share this path, so the last request wins whoever made it. `SessionView::pending_options` keeps `model` set until the queue is empty, so the model pill's spinner covers the whole sequence.

### D9. Launch surfaces

- Start page: `model_picker_button` and `header_slot` call `launch_model(agent, prefs.mode())`. `on_model_picked` calls `choose_launch_model(agent, prefs.mode(), key)`. `cycle_launch_mode` already notifies through the store.
- Setup: `choose_launch_model` with `Prefs::mode()`; the Model check keeps reading `launch_models`.
- Quick panel: `Picks::model` is removed. `model_label`, the launch request and the picker's `selected` override use `launch_model(agent, mode_now)`. A pick before the first prompt calls `choose_launch_model(agent, mode_now, key)`. `cycle_mode` needs no extra work: the label is derived.
- `AgentsStore::launch` resolves `model_to_launch(agent, &mode, request.model)`.

### D10. Shift+click in the quick panel

`QuickPanel::swap_model`: the first entry of `mode_recent_models(agent, mode)` whose key is not the current one. Before the first prompt it calls `choose_launch_model`; in a conversation `set_session_option(session, "model", key)` (a pick, so it is recorded and the next Shift+click swaps back). It returns early while `pending_options` contains `model`. The click handlers of `quick-model` and `quick-run-model` branch on `window.modifiers().shift`, as `quick-mode` does. The tooltips gain "Shift+click: previous model".

### D11. Settings

One `kit::switch` row in `QmtApp::settings_general` (`src/ui/settings.rs`, the General tab: "Sidebar, prompts and app data"), in a card of its own after the sidebar card (the image-send row is inside the collapsed "Advanced" section, where the setting would be hidden), built with `simple_row` like the "Fade in streamed text" row of the Appearance tab and using the same `Option<bool>` pattern with `AgentsStore::update_prefs`. Label "Switch model with the mode", help "Changing a session's mode changes its model to the one last used in that mode. The next prompt is sent without the previous model's cache."

## Risks / Trade-offs

- [A stray Tab changes the model] → Tab back restores it (D7 memory) and costs nothing unless a prompt was sent in between. The setting turns the app's switch off.
- [The agent moves the model on every mode change (its own bindings, DEV-8)] → Accepted. A mode with no target in the app, the setting off, or a mode change from elsewhere leaves the session on the agent's model for that mode (the model last set in that mode in the session, else the profile's starting model), not on the model it had. Where the app has a target it ends on it after a short window on the agent's binding, and "Same model sends nothing" holds only when the agent reports the target already. The app's tests use a fake RPC that does not move the model; the agent's behaviour was observed by hand (task 5.5).
- [The next prompt after a switch has no prompt cache] → Stated in the proposal and in the setting's description. Accepted by the user.
- [A model change during a running turn] → The user reports that the agent applies it from the next turn. The app adds no guard. Task 5.5 checks this by hand against a local agent and records the result; if the running turn is affected, the switch is deferred to `OpenSessionEvent::Idle` (the store already handles that event) and the spec requirement "Mode changes while a turn runs" is revised before archive.
- [A model used once in a session becomes the default for new sessions in that mode] → Intended ("last used wins"); the previous model is the highlighted row of the picker, one Cmd/Ctrl+M, Enter away.
- [Per-session memory is lost on restart] → The session then follows the mode's global list. A session that never changed mode in this run has no memory to lose.
- [`send_prompt` writes preferences] → Only when a list's order changes (D2).
- [The bonus constants make ranking feel arbitrary] → They are pinned by spec scenarios and the existing search table (D6).
- [Two in-flight changes describe the quick panel's model as the panel's own] → Task 6.2 amends `add-quick-session-panel`; the conflict is named in the proposal.
- [Delegate dialog rows now start with the delegate's route] → It follows the same rule as every other host; the dialog's own recent list and its storage are unchanged.

## Migration Plan

No data migration. `mode_models` starts empty, so on first run every mode starts on `launch_models[agent]` and the recent group shows `recent_models[agent]`, both as today. Rolling back to an older build ignores the two new keys.
