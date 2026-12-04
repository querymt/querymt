# Deviations

## DEV-1: Command row radius is the tool row's, not a theme radius
- Ref: design.md D6 ("a 1 px `p.border` outline at the theme radius"); task 3.3
- Planned: the outline uses the theme radius.
- Implemented: the outline uses the radius the tool rows use (8 px comfortable, 10 px compact), because `querymt-gpui` exposes no theme radius token to row renderers (no `theme().radius` or equivalent exists in `src/ui`).
- Why: no token to read; the tool row's radii keep the row beside tool rows consistent.
- Contradicts a requirement or design decision: no
- Status: resolved
- Ruling: the token exists: `gpui_kit` `Theme::radius`, which `theme/mod.rs` sets to 8 px. The reviewer added `kit::radius(cx)` and `RenderCtx::radius`, and `render_command` now uses `.rounded(rc.radius)`, as design D6 states.

## DEV-2: gpui-kit skills not loaded before drawing the row
- Ref: task instructions for 3.3 (load `gpui-kit` and `gpui-kit-design-guides`)
- Planned: load both skills before drawing the command row.
- Implemented: no skill-loading tool was available in this session; the row follows design D6 and the existing tool, compaction and user-message rows in `session_view.rs` (same tokens, `kit::icon`, `kit::spinner`, `kit::icon_button`, `code_block`, `clipped_with_more`).
- Why: tool not available.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: the reviewer read both guides from disk (`.agents/skills/gpui-kit-design-guides/references/design-guides.md`, `.agents/skills/gpui-kit/references/coding-guides.md`) and checked the row against them. It uses palette tokens only; the truncated `/name arguments` text has a tooltip; Copy is a non-essential shortcut on hover, as on the user and tool rows; and the identity and debug selectors are stable and keyed by the entry id. The one conflict, a hard-coded radius, is DEV-1, now resolved. Task 3.3 and the design do not mention loading the skills, so neither needs changing.
