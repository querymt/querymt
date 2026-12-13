## Why

A model ID does not identify the node that serves it. qmacp cannot select a model copy on a specific node, confirm the effective node, or verify a batch of delegate overrides before the first prompt. Scripts need explicit selection and verified results before sending a prompt.

## What Changes

- Add `--node` to `new`, `prompt --new`, `set-model`, and `models`. A model selection without `--node` defaults to the connected ACP server. On creation, `--node` alone pins the profile's current model. A pin requires an exact advertisement.
- Apply and verify explicit main-agent and delegate routes before the first prompt. Report the effective model and node in JSON.
- Add `delegates` and revision-checked `set-delegate-model`. Add per-delegate and wildcard options for new sessions. Effort-only edits leave model routes untouched. `--reset` removes the model, node, and effort overrides.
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
- `querymt-agent-runtime` (shared ACP handlers and `remote` paths): Advertise strict selection in `querymt/capabilities`. Accept `local` on model writes and qualify owner-relative bindings at the ACP boundary. **BREAKING** ACP behavior: an explicit provider peer ID on a delegate override now pins that node even if it is the owner. Preserve unqualified writes.
- **BREAKING** ACP and public Rust `#[typeshare]` types: `querymt/session/setDelegateModel` allows `SetDelegateModelRequest` to omit the model for revision-checked effort-only writes. Null still resets the model. `CapabilitiesInfo` gains an optional strict routing version. Report the `querymt-gpui` follow-up. Record the changes under Unreleased in `CHANGELOG.md` during implementation.
- `querymt-agent` (facade acceptance tests): Run the ACP fixture with and without mesh support. No changes to profile config, hooks, middleware, provider wire formats, the Extism contract, the session DB schema, Python or mobile bindings. No UI work is planned.
