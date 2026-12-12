## Why

A model ID does not identify the node that serves it. qmacp cannot select a model copy on a specific node, confirm the effective node, or manage a profile's delegate model overrides for one session. Scripts need explicit selection and verified results before sending a prompt.

## What Changes

- Add `--node` to `new`, `prompt --new`, `set-model`, and `models`. A model selection without `--node` defaults to the connected ACP server. On creation, `--node` alone pins the profile's current model. A pin requires an exact advertisement.
- Apply and verify explicit main-agent and delegate routes before the first prompt. Report the effective model and node in JSON.
- Add `delegates` and revision-checked `set-delegate-model`. Add per-delegate and wildcard options for new sessions. Effort-only edits leave model routes untouched.
- Document selection, ordering, readback, and failure recovery in qmacp docs and the qmacp skill.

## Non-goals

- Listing or changing a profile runtime's roster through `querymt/agents/list|add|remove`.
- Editing profile files, changing profiles on existing sessions, or changing where a delegate executes.
- UI changes, mesh grant or quota management, and server policy or authentication changes.
- Atomic batches or automatic rollback of a partially configured session.

## Capabilities

### New Capabilities

- `qmacp-session-models`: Node discovery, explicit model selection, readback, and session-scoped delegate model configuration.

### Modified Capabilities

None. ACP already exposes the effective main-agent binding in the model config option. No new readback method or field is needed.

## Impact

- `qmacp` (default features): New CLI flags and commands, additive JSON fields, and stricter success criteria for explicit model changes. **BREAKING** for scripts that rely on implicit cross-node fallback, unadvertised model IDs, or unverified success.
- `querymt-agent-runtime` (shared ACP handlers and `remote` paths): Advertise strict selection in `querymt/capabilities` and honor bounded catalog refresh for write preflight. Accept an explicit `local` selector on existing model writes. Preserve pins through execution and qualify owner-relative bindings at the ACP boundary. Support revision-checked effort-only delegate writes without replacing the model or node. **BREAKING** ACP behavior: an explicit provider peer ID on a delegate override now pins that node even if it is the owner, rather than inheriting a delegated route. Preserve unqualified writes. Record the changes under Unreleased in `CHANGELOG.md` during implementation.
- `querymt-agent` (facade acceptance tests): Run the ACP fixture with and without mesh support. Control changes are limited to additive capability metadata and effort-only delegate requests. No changes to profile config, hooks, middleware, provider wire formats, the Extism contract, the session DB schema, Python or mobile bindings. The capability payload gains an optional field; no UI work is required. A desktop client would need to opt in separately to strict selection.
