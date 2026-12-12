## Current contract at 522c467c

- qmacp sends the profile at creation (`crates/qmacp/src/client.rs:307`). It then applies mode, model, and effort (`crates/qmacp/src/session.rs:671`). `set-model` sends only the model ID and can echo it in the receipt (`crates/qmacp/src/commands.rs:924`).
- A `model` write decodes a full `_meta.querymt.modelEntry`, including `node_id` (`crates/agent-runtime/src/agent/handle/send_agent_config.rs:107`). For remote sessions, an omitted node defaults to the ACP viewer's peer ID. The profile branch does not switch the bound profile.
- ACP builds the model config option from the effective binding and includes `_meta.querymt.modelEntry.node_id` (`crates/agent-runtime/src/agent/handle/core.rs:321`, `crates/agent-runtime/src/agent/session_registry.rs:135`). Both load and resume return it (`crates/agent-runtime/src/agent/handle/core.rs:893`, `crates/agent-runtime/src/agent/handle/send_agent_lifecycle.rs:211`). qmacp drops this metadata (`crates/qmacp/src/session.rs:196`); event replay is not needed.
- `ModelEntry` has `node_id` and optional `node_label` (`crates/agent-runtime/src/model_registry.rs:29`). Inventory copies labels supplied by peers (`crates/agent-runtime/src/model_inventory.rs:1036`). qmacp only filters by query and provider (`crates/qmacp/src/session.rs:443`). Mesh nodes returns peer IDs and labels; mesh status returns the server's own peer ID (`crates/agent-runtime/src/control/remote.rs:165`, `crates/agent-runtime/src/control/mesh.rs:132`).
- The delegate methods read profile assignments and perform revision-checked writes (`crates/agent-runtime/src/agent/handle/ext_profiles.rs:152`, `crates/agent-runtime/src/agent/handle/ext_profiles.rs:324`). The request requires a nullable model and accepts omitted, null, or explicit effort (`crates/agent-runtime/src/control/delegate_models.rs:100`). Reads can use the durable store or legacy cache (`crates/agent-core/src/delegation/model_overrides.rs:180`). The server emits `querymt/session/delegateModelsChanged` as an invalidation (`crates/agent-runtime/src/acp/shared.rs:770`). qmacp does not call either method today. The `querymt/agents/*` roster methods are profile-wide and out of scope (`crates/agent-runtime/src/agent/handle/ext_roster.rs:1`).

## Decisions

### Resolve the node before selecting a model

Reserve `local`. Match an exact peer ID before an exact, case-sensitive label. Use `querymt/mesh/nodes` for peers and `querymt/mesh/status` for the connected server identity when advertised. Deduplicate discovery results by ID before checking ambiguity. Do not use `managed_peer_ids` as live discovery. Report unknown selectors separately from known peers whose catalog is unavailable. Use separate model and node arguments; splitting on `@` would change valid model IDs.

Require an exact `provider/model` advertisement on the selected node. A provider-wide entry or an unlisted configured model does not count. Use the local catalog for local selection. Keep profile-specific server validation. Never send inference to check availability.

For pin preflight, use `querymt/refreshModels` with `wait_for_completion: true`. The current handler returns immediately (`crates/agent-runtime/src/agent/handle/ext_models.rs:25`). Add a bounded wait and return the completed catalog with `meta.remote_node_availability`. Reuse grant-filtered `GetProviderCatalog`. Require `available` for the selected peer in the completed catalog. Cached entries from an unavailable or unknown peer do not count. Check every new delegate pin before any delegate write.

### Enforce the pin without a new readback method

Use `session/set_config_option` with `configId: model` and a complete `_meta.querymt.modelEntry`. Use `querymt/session/setDelegateModel` for delegates. Advertise pins and effort-only writes with `strict_model_routing_version: 1` in `querymt/capabilities`. Use the existing node fields for a peer ID or `local`. Translate `local` to the connected ACP server's peer ID before forwarding to a different owner. Qualify owner-relative readback using the known owner ID.

Accept the existing `local` sentinel on model writes. Keep it and explicit peer IDs distinct from an inherited route. Today, the main write parses only a peer ID and may treat an explicit local pin as a no-op (`crates/agent-runtime/src/agent/session_actor.rs:1714`). Provider setup already honors explicit local routes (`crates/agent-runtime/src/session/provider.rs:524`). Delegation can inherit another node when no node is set (`crates/agent-runtime/src/delegation/core.rs:936`). The owner currently drops its own peer ID from an override. Store that pin instead. Preserve legacy unqualified writes. Keep pins distinguishable on remote readback (`crates/agent-runtime/src/agent/handle/remote_sessions.rs:110`). Translate a local sentinel into the physical owner ID before forwarding to a different execution node. Do not move delegate execution.

Read the existing model config option with a fresh `session/resume` or `session/load` after setup. A write acknowledgement, event, or catalog match is not readback. An explicit null node in older readback means owner-local, not necessarily ACP-server-local. Report unknown if node metadata or the needed ownership context is absent. Verify that an explicit pin is not inherited.

Keep `model` strings and config maps. Add `node: {id, label, local}` alongside the main model in status and receipts. Use `node: null` for unknown routes. For non-mesh local use `{id: null, label: "local", local: true}`. Use a peer's ID when its label is unknown. Keep raw `inspect --full` unchanged. Inventory keeps snake_case fields and adds `local`. Filter original per-node entries before normalizing output.

### Apply settings in stages and verify before prompting

Select the profile at creation. With `--node` alone, read the new session's main model before changing mode and pin that exact model. With neither flag, do not write a main route. A mode switch can select a different binding (`crates/agent-runtime/src/agent/session_actor.rs:1630`). After an acknowledged first pin, carry the pair into the requested mode before setting effort. Do not write to unvisited modes, reapply the profile, or retry an uncertain write. Verify the final pair before prompting.

```mermaid
sequenceDiagram
    participant C as qmacp
    participant A as ACP server
    C->>A: Check required capabilities and resolve explicit selectors
    C->>A: Create session with profile
    A-->>C: Created session ID
    opt Model or node flag supplied
        opt Node only
            C->>A: Read the new session's main model
        end
        C->>A: Check exact advertisement and set model plus node
        A-->>C: Acknowledge the pin
    end
    opt Requested mode or effort
        C->>A: Set requested mode if present
        opt Mode changed and a pin was set
            C->>A: Set the same pair in the target mode
        end
        C->>A: Set requested effort if present
    end
    opt Delegate options supplied
        C->>A: Read assignments and revision
        C->>A: Preflight new pins only
        loop Each delegate in ID order
            C->>A: Set assignment with expected revision
            C->>A: Read back and verify assignment and revision
        end
    end
    C->>A: Read effective main model and node
    A-->>C: Current config options
    alt All requested settings verified
        C-->>C: Report configured state
        opt Prompt with new session
            C->>A: Submit first prompt
        end
    else Setup rejected or unverified
        C-->>C: Return nonzero with recovery IDs; do not prompt
    end
```

### Compose delegate assignments without changing the roster

Split `AGENT=VALUE` at the first `=`. Expand `*` from the current assignments. Named values win per field. Quote `*=gpu-node` in shell examples. Different nodes must result from explicit choices, not missing models.

- A model assignment pins that model. If no node was assigned, pin to `local`.
- A node-only assignment keeps the delegate's override model or configured default. Fail if neither is known.
- An effort-only assignment preserves the route, whether inherited or pinned. This also applies to standalone `--effort`. Skip catalog and node checks for that write.

Use one revision-checked `setDelegateModel` write per delegate. For effort only, omit `modelId` and `nodeId`, and send `reasoningEffort`. The current request rejects an omitted model. Add a preserve case for guarded effort-only writes. Preserve the stored route under the same revision check; do not reconstruct it from projected readback. Omitted effort preserves it, `inherit` sends null, and `auto` sends the explicit string. Clear sends `modelId: null` with no `nodeId`. **Provisional:** Clear also sends `reasoningEffort: null`.

Read `delegateModels` after each write. Verify model, node, effort, and the acknowledged revision. A verified no-op may keep the revision. Use the verified snapshot for the next write. Notifications only invalidate reads. Stop on conflict or lost reply. Report partial success instead of replaying writes or attempting rollback.

### Mesh policy, errors, and older servers

Follow `add-qmacp-mesh-access` for capability checks, JSON, and recovery. Directional grants filter catalogs. A visible model grants no rights and reserves no quota. Keep model-pass and authorization rules for hosted inference. Preserve typed denial, unavailable, and quota errors. Do not edit grants or probe undisclosed models. Execution fails on the pinned node if it becomes unavailable or is denied.

| Result | Exit | Stdout and recovery |
| --- | --- | --- |
| Success | `0` | JSON `ok: true`; streaming success keeps the existing terminal `done` contract. |
| Invalid routing options after parsing, ambiguous or unknown selector, invalid delegate input | `1` | JSON `ok: false`, `code`, and an error; name candidates or the failed input when known. |
| ACP connection or transport failure | `2` | Existing connection class; mark a write as unknown if a reply was lost. |
| Unsupported capability, known node unavailable, model not advertised, server rejection, revision conflict, or failed verification | `3` | Include route, typed server details when present, and expected/observed values or revision. |
| Deadline elapsed | `4` | Existing timeout class; preserve stage and any uncertain write context. |

Keep the existing request error classifier for transport failures and timeouts. Configuration errors after creation retain `recovery.sessionId`, `creationState: created`, `deliveryState: not_submitted`, and `stage: configure`. Include the delegate ID, expected revision, and confirmed earlier assignments for a failed delegate batch. Track config write state separately from prompt delivery: rejected, unknown, or acknowledged but unverified. After a lost reply, the operator reads `status` or `delegates` before deciding whether to retry. Do not close or recreate a partial session.

Check support before creation or mutation where possible. Pins require strict-routing v1 and catalog refresh. Effort-only writes require strict-routing v1 but no catalog refresh or mesh discovery. All verified delegate writes require both delegate methods. Clear needs no catalog refresh. `delegates` only requires the read method and a supported response version. Peer selectors require node discovery, not mesh access management v1. Older servers keep supported model and status reads and creation without pins. If an older owner rejects a forwarded write, report it without downgrading.

## Implementation boundaries

Change `qmacp` command parsing and receipts in `commands.rs`, request metadata in `client.rs`, and readback and recovery in `session.rs`. Reuse mesh discovery handling in `mesh.rs`. Change the shared ACP model handlers and capability reporting in `querymt-agent-runtime`; forwarding, peer catalog checks, and provider routing use its `remote` paths. Keep strict local selection usable without `remote`. Use the existing session control binding and delegate assignment storage. No dependency, migration, provider WASM, Python, mobile-ffi, or UI implementation is planned.

## Open questions for the owner

What should `set-delegate-model --clear` do to a separate effort override?
(a) Clear both (provisional): return to the profile model and inherit parent effort. (b) Clear only the model: keep the existing effort override.
(c) Separate flags: let callers reset either setting independently, with more CLI surface. No additional flag is specified here.
