# Deviations

## DEV-1: Four existing palette tests edited beyond the `open_palette` helper
- Ref: task 1.4, 2.1 (constraint: existing palette test bodies unchanged)
- Planned: only the `open_palette` helper changes; the tests keep their bodies.
- Implemented: (a) `typing_in_the_palette_filters_the_rendered_rows` calls `toggle_palette(Scope::Commands, ..)` directly, sets the query `>free context` and filters with `scope_of(&query).1`, because a query without `>` is now the session scope; (b) `closing_without_confirming_restores_the_theme` passes `Scope::Commands` to its direct `toggle_palette` call; (c) two `assert_eq!(app.palette_mode, PaletteMode::Commands)` became `PaletteMode::Search` (the rename of task 1.1).
- Why: the signature of `toggle_palette` and the variant name changed by design (D1, D2); (a) also needed the prefix because typing in the palette now picks the scope. The assertions' meaning is unchanged.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted: the edits follow from the planned signature change (D2) and rename (D1); each assertion keeps its meaning. Task 1.4's Verify line now names them.

## DEV-2: Escape closes the palette when only a prefix is typed
- Ref: command-palette / Two shortcuts open the palette (not specified)
- Planned: nothing; the kit's Escape clears a non-empty search first.
- Implemented: a `capture_action` for the kit's `Cancel` on the palette card closes the palette when the search is only a prefix (`>`, `> `, `>/`, `/`).
- Why: Cmd+Shift+P opens with `>`; without this, the existing test `escape_closes_the_palette_and_focuses_the_prompt` (Escape once closes) failed, because Escape cleared the `>` and left the palette open in the session scope. A longer search still takes the kit's two-step Escape.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted: no requirement specifies Escape in the scoped palette, and without it Cmd+Shift+P, Esc would leave the palette open (the existing Escape test). The theme list's Escape (desktop-themes) is untouched. Recorded in design D2.

## DEV-3: Theme list placeholder
- Ref: design D7 ("The theme list keeps its own")
- Planned: the theme list keeps its placeholder.
- Implemented: the theme list had no placeholder of its own (it shared the commands one, which named sessions), so it now reads "Search themes…".
- Why: the old shared text would name sessions, which no scope lists any more.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted: the theme list had no placeholder of its own, so D7's "keeps its own" could not hold literally; "Search themes…" names what it searches. Design D7 updated.

## DEV-4: `palette-empty` text asserted through `empty_line`
- Ref: task 2.3 ("assert the `palette-empty` selector's text")
- Planned: read the selector's text.
- Implemented: `debug_selector` only yields bounds, so the tests assert the text `QmtApp::empty_line` returns (the function the footer renders) and that the `palette-empty` selector is drawn with no rows.
- Why: GPUI's test context cannot read an element's text by selector.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted: GPUI's test context exposes a debug selector's bounds only; the tests check the selector is drawn, the text the footer renders and that no row is drawn. Task 2.3's Verify line updated.

## DEV-5: `palette_groups` keeps its signature; new `scoped_groups`
- Ref: design D3
- Planned: `palette_groups` split by scope.
- Implemented: `palette_groups(cx)` returns the command-scope groups (or the theme list), `slash_group` is extracted, and `scoped_groups(query, cx)` picks the scope and filters (`session_groups` builds the session scope). `session_rows` returns `Vec<&SessionSummary>` (not owned) so 5,000 summaries are not cloned per frame.
- Why: the existing tests call `palette_groups(cx)` unchanged; borrowing keeps the 5,000-session build under budget (task 3.6).
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted: same behaviour and one build per frame as D3 requires (checked by `palette_rows_are_built_once_per_frame`); borrowing in `session_rows` is an internal signature. Design D3 and D4 updated.

## DEV-6: Slash empty-state line also for a non-empty slash search
- Ref: command-palette / Slash scope without a session, with a session without commands
- Planned: the two lines for `/`.
- Implemented: the line is shown whenever the slash scope has no slash group (no open session, or none advertised), whatever text follows `/`.
- Why: "no commands" is true for any text; a generic "no results" would be wrong.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted: the spec's two scenarios hold, and "needs an open session" / "has no commands" stays true for any text after `/`. Design D7 updated.

## DEV-7: Settings shortcut list updated
- Ref: task 4.1 (lists `keys.rs`, `mod.rs`, `knowledge/ui.md`)
- Planned: not named.
- Implemented: Settings > Keyboard shortcuts (`src/ui/settings.rs`) lists "Switch session" (Cmd/Ctrl+P) and "Toggle command palette" (Cmd/Ctrl+Shift+P).
- Why: the list would otherwise say Cmd/Ctrl+P toggles the command palette.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted: keeps the in-app shortcut list consistent with the new bindings; no requirement or decision touched. Task 4.1 updated.
