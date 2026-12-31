# Deviations from add-session-titles (#1322)

| #1322 | Here | Why |
| --- | --- | --- |
| `[agent.session_title]` in each profile | `[services.session_title]` in the application file | One model for all profiles |
| `automatic = false` for manual use only | No such key | The owner wants no separate switch |
| Invalid settings fail the profile | Only the service fails; chat works | Global service contract |
| ACP method `querymt/session/regenerateTitle` | Service operation `regenerate` | No second endpoint |
| Regenerating clears a manual name | The name stays; the new title is kept below it and the user is told | Manual titles always win |
| Usage charged to the turn that ended | A maintenance cycle of the same session | The turn is over, and its price limit should not count a title |
| New `purpose` value `session_title` on the wire | `compaction` with `service: "session_title"` | Earlier versions fail on an unknown purpose and could not open the session |
| Four concurrent jobs, one per session | No limit | A session has one automatic attempt; the revision settles concurrent requests |
| Bounded SQL that decodes message JSON | The normal history reader | Message content can be stored in blobs now |
| Per-request output limits of 96 or 2,048 tokens | One limit of 2,048 set on the provider | One rule; the title length is checked anyway |
| Migration 0043, search index rebuilt | Migration 0049, one trigger replaced | 0043 is taken; the current index has a name column |

`DEV-12` of #1322 (one row with a trailing button that acts at once) is implemented as decided.

## Open

- A slash command contributes its expanded prompt text, because the history does not mark it.
- A first turn that a mesh peer prompts in a session created on this node counts like a turn of the user; the event does not name the sender.
- Usage already streamed for a title may not be recorded if a shutdown interrupts the request.
