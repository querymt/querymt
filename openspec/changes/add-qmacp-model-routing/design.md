## Current contract at 8e647dfed

- qmacp sends the profile at creation (`crates/qmacp/src/client.rs:449` `new_session`). It then applies mode, model, and effort (`crates/qmacp/src/session.rs:717` `apply_config`). `set-model` sends only the model ID and can echo it in the receipt (`crates/qmacp/src/commands.rs:1401` `set_model`).
- A `model` write decodes a full `_meta.querymt.modelEntry`, including `node_id` (`crates/agent-runtime/src/agent/handle/send_agent_config.rs:200` `requested_model_node`). For remote sessions, an omitted node defaults to the ACP viewer's peer ID. The profile branch does not switch the bound profile.
- ACP builds the model config option from the effective binding and includes `_meta.querymt.modelEntry.node_id` (`crates/agent-runtime/src/agent/handle/core.rs:396` `session_config_options`, `crates/agent-runtime/src/agent/session_registry.rs:140` `model_config_option`). Both load and resume return it (`crates/agent-runtime/src/agent/handle/core.rs:1113` `load_session`, `crates/agent-runtime/src/agent/handle/send_agent_lifecycle.rs:169` `handle_resume_session`). qmacp drops this metadata (`crates/qmacp/src/session.rs:197` `config_status`); event replay is not needed.
- `ModelEntry` has `node_id` and optional `node_label` (`crates/agent-runtime/src/model_registry.rs:29`). Inventory copies labels supplied by peers (`crates/agent-runtime/src/model_inventory.rs:1066` `query_peer_catalog`). qmacp only filters by query and provider (`crates/qmacp/src/session.rs:448` `filter_models`). Mesh nodes returns peer IDs and labels; mesh status returns the server's own peer ID (`crates/agent-runtime/src/control/remote.rs:178` `list_remote_nodes`, `crates/agent-runtime/src/control/mesh.rs:257` `status`).
- The delegate methods read profile assignments and perform revision-checked writes (`crates/agent-runtime/src/agent/handle/ext_profiles.rs:152` `owner_delegate_models`, `crates/agent-runtime/src/agent/handle/ext_profiles.rs:324` `owner_set_delegate_model`). The request requires a nullable model and accepts omitted, null, or explicit effort (`crates/agent-runtime/src/control/delegate_models.rs:100` `SetDelegateModelRequest`). Reads can use the durable store or legacy cache (`crates/agent-core/src/delegation/model_overrides.rs:180` `resolve`). The server emits `querymt/session/delegateModelsChanged` as an invalidation (`crates/agent-runtime/src/acp/shared.rs:803` `QMT_NOTIFICATION_DELEGATE_MODELS_CHANGED`). qmacp exposes both methods through `ext querymt` (`crates/qmacp/ext/querymt.toml:96`, `crates/qmacp/ext/querymt.toml:112`). The `querymt/agents/*` roster methods are profile-wide and out of scope (`crates/agent-runtime/src/agent/handle/ext_roster.rs:113` `handle_ext_agents_list`).

## Decisions

### Resolve the node before selecting a model

Reserve `local`. Match an exact peer ID before an exact, case-sensitive label. Use `querymt/mesh/nodes` for peers and `querymt/mesh/status` for the connected server identity when advertised. Deduplicate discovery results by ID before checking ambiguity. Do not use `managed_peer_ids` as live discovery. Report unknown selectors separately from known peers whose catalog is unavailable. Use separate model and node arguments; splitting on `@` would change valid model IDs.

Require an exact `provider/model` advertisement on the selected node. A provider-wide entry or an unlisted configured model does not count. Use the local catalog for local selection. Keep profile-specific server validation. Never send inference to check availability.

Reuse the `querymt/refreshModels` request with `wait_for_completion: true` that qmacp already sends (`crates/qmacp/src/commands.rs:947` `models`). The handler returns the grant-filtered catalog and `meta.remote_node_availability` (`crates/agent-runtime/src/agent/handle/ext_models.rs:44` `handle_ext_refresh_models`). Require `available` for the selected peer. Cached entries from an unavailable or unknown peer do not count. Check every new delegate pin before any delegate write.

### Enforce the pin without a new readback method

Use `session/set_config_option` with `configId: model` and a complete `_meta.querymt.modelEntry`. Use `querymt/session/setDelegateModel` for delegates. Advertise pins and effort-only writes with `strict_model_routing_version: 1` in `querymt/capabilities`. Use the existing node fields for a peer ID or `local`. Translate `local` to the connected ACP server's peer ID before forwarding to a different owner. Qualify owner-relative readback using the known owner ID.

Preserve the current binding check (`crates/agent-runtime/src/agent/session_actor.rs:1904` `is_current_binding`) and provider routing (`crates/agent-runtime/src/session/provider.rs:637` `build_provider_snapshot_with_route`). Delegation can inherit another node when no node is set (`crates/agent-runtime/src/delegation/core.rs:1165` `resolve_delegate_provider_node`). For an owner-local delegate pin, use the absent node as the local catalog lookup key but store the selected owner ID (`crates/agent-runtime/src/agent/handle/ext_profiles.rs:422` `owner_set_delegate_model`). Qualify the route on remote readback (`crates/agent-runtime/src/agent/handle/remote_sessions.rs:110` `qualify_owner_model`). Do not move delegate execution.

Read the existing model config option with a fresh `session/resume` or `session/load` after setup. A write acknowledgement, event, or catalog match is not readback. An explicit null node in older readback means owner-local, not necessarily ACP-server-local. Report unknown if node metadata or the needed ownership context is absent.

For a cached file, expect the `default_recipe` ID from its `querymt/models` entry when present. For the profile's own model, expect the file ID instead. Verify that ID and the selected node. Fail on any other readback. Name the applied recipe or file in the receipt. See `add-model-recipes` / `model-recipe-sessions` / `A covered cached file runs with its default recipe` (`openspec/changes/add-model-recipes/specs/model-recipe-sessions/spec.md:219`).

Keep `model` strings and config maps. Add `node: {id, label, local}` alongside the main model in status and receipts. Use `node: null` for unknown routes. For non-mesh local use `{id: null, label: "local", local: true}`. Use a peer's ID when its label is unknown. Keep raw `inspect --full` unchanged. Inventory keeps snake_case fields and adds `local`. Filter the original entries, then attach `--usage` before normalizing node IDs and labels. `crates/qmacp/src/models_usage.rs:56` `attach` uses an absent node ID for local account lookups.

### Apply settings in stages and verify before prompting

Select the profile at creation. With `--node` alone, read the new session's main model before changing mode and pin that exact model. With neither flag, do not write a main route. A mode switch can select a different binding (`crates/agent-runtime/src/agent/session_actor.rs:1750` `commit_mode_transition`). After an acknowledged first pin, carry the pair into the requested mode before setting effort. Do not write to unvisited modes, reapply the profile, or retry an uncertain write. Verify the expected model and selected node before prompting.

Keep #1356's `prompt --cwd` for reopening an existing session. Reject creation-only routing flags in direct and `exec` validation, with or without `--cwd`. Keep qmcp's rejection of `cwd` on existing sessions unchanged.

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

Split `AGENT=VALUE` at the first `=`. Expand `*` from the current assignments. Named values win per field. Use `'*=<label>'` in shell examples. Different nodes must result from explicit choices, not missing models.

- A model assignment pins that model. If no node was assigned, pin to `local`.
- A node-only assignment keeps the delegate's override model or configured default. Fail if neither is known.
- An effort-only assignment preserves the route, whether inherited or pinned. This also applies to standalone `--effort`. Skip catalog and node checks for that write.

Use one revision-checked `setDelegateModel` write per delegate. For effort only, omit `modelId` and `nodeId`, and send `reasoningEffort`. The current request rejects an omitted model. Add a preserve case for guarded effort-only writes. Preserve the stored route under the same revision check; do not reconstruct it from projected readback. Omitted effort preserves it, `inherit` sends null, and `auto` sends the explicit string. `--reset` sends `modelId: null` and `reasoningEffort: null` without `nodeId`. It restores the profile model and inherited parent effort. Reject model, node, and effort arguments with `--reset`.

Read `delegateModels` after each write. Verify model, node, effort, and the acknowledged revision. A verified no-op may keep the revision. Use the verified snapshot for the next write. Notifications only invalidate reads. Stop on conflict or lost reply. Report partial success instead of replaying writes or attempting rollback.

### Mesh policy, errors, and older servers

Follow `openspec/specs/qmacp-mesh-access/spec.md:11` for capability checks, JSON, and recovery. Directional grants filter catalogs. A visible model grants no rights and reserves no quota. Keep model-pass and authorization rules for hosted inference. Preserve typed denial, unavailable, and quota errors. Do not edit grants or probe undisclosed models. Execution fails on the stored provider node if it becomes unavailable or is denied.

| Result | Exit | Stdout and recovery |
| --- | --- | --- |
| Success | `0` | JSON `ok: true`; streaming success keeps the existing terminal `done` contract. |
| Invalid routing options after parsing, ambiguous or unknown selector, invalid delegate input | `1` | JSON `ok: false`, `code`, and an error; name candidates or the failed input when known. |
| ACP connection or transport failure | `2` | Existing connection class; mark a write as unknown if a reply was lost. |
| Unsupported capability, known node unavailable, model not advertised, server rejection, revision conflict, or failed verification | `3` | Include route, typed server details when present, and expected/observed values or revision. |
| Deadline elapsed | `4` | Existing timeout class; preserve stage and any uncertain write context. |

Keep the existing request error classifier for transport failures and timeouts. Configuration errors after creation retain `recovery.sessionId`, `creationState: created`, `deliveryState: not_submitted`, and `stage: configure`. Include the delegate ID, expected revision, and confirmed earlier assignments for a failed delegate batch. Track config write state separately from prompt delivery: rejected, unknown, or acknowledged but unverified. After a lost reply, the operator reads `status` or `delegates` before deciding whether to retry. Do not close or recreate a partial session.

Check support before creation or mutation where possible. Pins require strict-routing v1 and catalog refresh. Effort-only writes require strict-routing v1 but no catalog refresh or mesh discovery. All verified delegate writes require both delegate methods. `--reset` needs no catalog refresh. `delegates` only requires the read method and a supported response version. Peer selectors require node discovery, not mesh access management v1. Older servers keep supported model and status reads and creation without pins. If an older owner rejects a forwarded write, report it without downgrading.

## Implementation boundaries

Change `qmacp` command parsing and receipts in `commands.rs`, request metadata in `client.rs`, and readback and recovery in `session.rs`. Reuse mesh discovery handling in `mesh.rs`. Change the shared ACP model handlers and capability reporting in `querymt-agent-runtime`; forwarding, peer catalog checks, and provider routing use its `remote` paths. Keep strict local selection usable without `remote`. Use the existing session control binding and delegate assignment storage. No dependency, migration, provider WASM, Python, mobile-ffi, or UI implementation is planned.
