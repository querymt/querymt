# Design

Paths starting with `src/` and `knowledge/` are relative to `crates/querymt-gpui`.

## Context

See proposal.md for the motivation. What shapes the approach:

- `src/session/worktree_reply.rs` `WorktreeReply::decode` reads a reply once, when the command row is built, and is UI-free. It has no `gc` arm, so the reply becomes `WorktreeReply::Json`. The test `gc_reply_lists_workspaces` pins that.
- `src/ui/session_view/tool_cards.rs` `reply_card` draws the variants. Live and replayed replies take the same path (`src/session/projection.rs`), and Copy copies the indented reply text whatever the card shows (`src/ui/session_view/items.rs` `render_command`).
- The reply is `WorktreeGcReport` in `crates/agent-services/src/worktree/gc.rs`: `repository`, `dry_run`, `entries`, optional `note`. An entry has `workspace_id`, `branch`, `lifecycle_before`, `lifecycle_after`, `action` and, only when present, `reason`, `detail`, `retained_refs`, `pruned_refs`.
- `tool_cards.rs` is on the exception list of `src/source_budget_tests.rs` with a ceiling of 3,151 production lines. The test also fails when the file is more than 500 lines below its ceiling; at 2,658 lines it is 7 lines above that limit.
- The signature of a command row (`src/ui/session_view/render_ctx.rs`) covers every `expanded` key that contains the row's key.

## Goals / Non-Goals

**Goals:**

- The outcome of a report of about 100 entries can be read without scrolling through it.
- No decoding, grouping or sorting while drawing.

**Non-Goals:**

- Sharing Rust types with the agent. The app reads replies by field name, as for the other cards.
- Virtualizing rows inside a transcript row.

## Decisions

### D1: Decode into sections, once

`WorktreeReply` gains `Gc(Box<GcReply>)`. `GcReply` holds `dry_run`, `total`, `note` and `sections: Vec<GcSection>`; a section has its kind (removed, reconciled, refs pruned, or kept with a reason string) and its entries. `decode("gc", …)` groups and orders them:

1. removed, checkout missing, refs expired;
2. kept with a reason that needs attention (`recovery_needed`, `check_failed`, `refused`);
3. kept with any other reason, in order of first appearance.

Empty sections are not made. The headline text is a pure function on `GcReply`, so tests check the wording without a window.

*Alternative:* keep a flat list and group in the card. That repeats the work for every drawn frame and puts the order out of reach of unit tests.

### D2: Lenient about reasons, strict about actions

A reason is only a label, so it is kept as a string and shown with `_` as spaces; a new reason needs no app change. A kept entry without a reason goes under `Kept`. An action decides the counts, so an unknown one makes `decode` return the JSON fallback for the whole reply. An entry without `workspace_id` or `action` does the same.

*Alternative:* an "Other" section for unknown actions. The headline would then have to describe an outcome the app does not understand, for a command that deletes things.

### D3: The full workspace ID, not the branch

Workspace IDs are UUIDv7: the leading characters are a timestamp, so a short prefix is the same for worktrees created together, which is the normal case for delegates. The branch is always `qmt/workspace/<id>` and adds nothing. The row shows the full ID, truncated only when the row is too narrow.

*Alternative:* `short_owner`-style eight characters with a tooltip. It is ambiguous here, and the ID is what `/worktree status <id>` and `/worktree recover <id>` need.

### D4: Collapsible sections, not a table

The outcomes have different fields (refs kept, refs expired, a reason with a sentence), and the task is to scan groups, so the card is a list of sections and not a `Table`. One rule covers all sizes:

- sections are open by default when `total <= 8`, else collapsed;
- the key `{row key}:gc-{section}` in `expanded` *inverts* that default. The reply never changes, so neither does the default, and one key is enough;
- an open section shows `line_cap(section key, 20)` rows, then "N more worktrees" under `more_key(section key)`.

Both keys contain the row key, so the row's signature already covers them.

A section heading is a ghost `kit::button` with a chevron, the title and the count, so it can be reached and toggled with the keyboard.

*Alternative:* cap the whole report at N lines like the JSON view. The first section would then hide the kept worktrees and their reasons.

### D5: Quiet colours

Only the attention reasons of D1 use `p.warn`, together with a `TriangleAlert` icon. Everything else is neutral, `dry run` included (`kit::chip`). A removal is the outcome that was asked for, so it is not shown in the danger colour. The reply's `note` uses the existing `note` helper: one line until clicked open.

A kept entry shows its detail under the ID, dim and wrapped, passed through `tidy_workspace_error`, which drops the repeated "workspace <id>". When `lifecycle_after` is `archived` and `lifecycle_before` is not, the row adds "now archived", or "would be archived" for a dry run: a collection can archive a worktree and then refuse its removal, and nothing else in the reply's summary says so.

### D6: A module of its own

The card goes to `src/ui/session_view/tool_cards/worktree_gc.rs`, a child module of `tool_cards.rs`, so it uses that file's private helpers (`mono_text`, the neutral variant of `note`, `more_files`) without making them wider. `tool_cards.rs` gains the `mod` line and one arm in `reply_card`. `more_files` takes the noun as a parameter, so that the acceptance card and this card share it. No code moves out of `tool_cards.rs`, because that would trip the lower limit of its budget entry.

## Risks / Trade-offs

- [Opening every section of a large report makes a tall row] → Sections start collapsed and list 20 rows each.
- [The reply gains a new action] → The reply is shown as JSON until the app knows it (D2), as it is today.
- [Inverted keys are easy to misread] → The rule is in one function, `section_open`, used by the heading and the body, and tested on both sides of the 8-entry limit.
- [Drawn text cannot be read back in window tests] → Wording is tested on the pure functions of the session layer; window tests check that elements exist through debug selectors, as the other cards do.
