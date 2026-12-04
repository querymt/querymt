# Deviations

## DEV-1: Fill tests hold pure helpers, not `read_output` and `diff_rows` output
- Ref: tasks.md 1.1, 1.2 (`expanded_file_read_and_fetch_over_glass`, `expanded_edit_over_glass`)
- Planned: `code::read_output(.., flat = true, ..)` has no background (and `p.bg` with `flat = false`); `diff_rows` still tints with `p.success` / `p.danger` at their alphas.
- Implemented: the fill of the code cards moved into a pure `code::card_fill(p, flat) -> Option<Hsla>` (public in `code.rs`, used by `code_card`, which `read_output` calls), and the diff tints into a pure `diff_tints(p)` used by `diff_rows`; the tests hold those. `read_output` returns a `Div` with no fill of its own (the fill is painted by the code cards it builds, returned as `AnyElement`), and `diff_rows` returns `AnyElement`s, so neither is inspectable.
- Why: the fills are not observable through the test context (tasks.md intro says tests hold them at the helpers that choose them). `diff_rows` is additionally checked for its counts.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted. `code_card` and `diff_rows` read their fills from the helpers the tests hold, so the tests pin the colour actually painted; this is the approach the tasks.md intro and design D5 prescribe. tasks.md 1.2 updated to name `code::card_fill` and `diff_tints`.

## DEV-2: The waiting bubble's open fill is gated on glass
- Ref: tasks.md 2.1, design D2
- Planned: change the waiting bubble's open fill from `p.bg.blend(hover)` to `p.card_hover`.
- Implemented: `p.card_hover` when the pane is over a material (`glass`), `p.bg.blend(hover)` otherwise.
- Why: spec scenario "Activity row without a material" says the bubble looks as before this change without a material; `card_hover` for every palette would change the main window's open bubble.
- Contradicts a requirement or design decision: no (departs from the wording of D2 / task 2.1 to meet the spec scenario)
- Status: accepted
- Ruling: accepted. D2 is titled "over a material", and the design goal "The main window and any opaque palette render exactly as before" plus the spec scenario "Activity row without a material" require the opaque case unchanged; `p.bg.blend(card_hover)` differs from `card_hover` when `card_hover` is translucent. design.md D2 and tasks.md 2.1 updated to gate the open fill on glass.

## DEV-3: 2.3 contrast test uses `chip` directly
- Ref: tasks.md 2.3
- Planned: `text` and `muted` over `chip` over the material's worst backdrop, "computed the same way as `text_passes_over_the_worst_backdrop`".
- Implemented: `activity_text_over_a_white_window` in `hud.rs` does that, using `p.chip` (what `dock_fill` returns over glass) rather than calling `dock_fill`, which is private to `session_view` (a private module). It passes for every chrome in `every_chrome()`, light and dark; no token was changed. The existing test already covers `chip` as a ground; the new one is the named, dock-specific one.
- Why: not exposing `session_view` internals for a test.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted. Task 2.3 itself asks for "`text` and `muted` over `chip`"; `running_tool_over_glass` pins `dock_fill(.., true).0 == p.chip`, so the two tests together hold the dock's text contrast. tasks.md 2.3 updated to say so.
