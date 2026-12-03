# Proposal: One mesh protocol and one mesh mode

## Why

The mesh carries two wire protocols and two modes. A node started without an access policy store dispatches inbound requests through kameo's own message registry with no grants; a node with a store dispatches them through the ingress router. Every remotely reachable message is therefore registered twice, every outbound request first selects a protocol, and every access check takes the protocol as an argument. The only remaining users of the mode without policy are the Python binding's default, one Rust example and the shared mesh of the runtime test suite. Compatibility with nodes that speak only the old protocol is no longer wanted.

## What Changes

- **BREAKING** Every mesh runtime enforces peer access. There is no mode without an access policy. A runtime started without a policy file keeps grants in memory for its lifetime.
- **BREAKING** The legacy wire protocol is removed. A node neither sends nor serves protected requests in it. A peer that does not speak the sharing protocol is reported as running an incompatible build; no request is retried in another format.
- **BREAKING** Access rules no longer depend on the protocol: Custom and Full grants apply the same way to every peer.
- **BREAKING** The peer access report over ACP loses the `legacy` status. A peer that cannot be asked reports `incompatible` or `unavailable`.
- **BREAKING** Python `querymt.MeshRuntime.lan()`: without `peer_access_store` it no longer lets every connected peer use shared providers. It keeps grants in memory, `lan_access` no longer requires a store, and its default stays `"none"`. A script that shares a provider on a trusted LAN passes `lan_access="full"`.
- **BREAKING** `querymt-remote` Rust API: `bootstrap_mesh_runtime` starts a runtime with access policy; `bootstrap_mesh_runtime_guarded` and `bootstrap_mesh_handle` are removed; `SharingProtocol`, `InboundDelivery`, `ask_remote_with_timeout`, `ask_with_sharing*`, `with_sharing_protocol` and `is_legacy_access_denial` are removed; `MeshHandle::inbound_router` and `quota_store` no longer return `Option`; `MeshHandle::sharing_egress` returns the new type `MeshEgress`.
- Remotely reachable messages are registered once, on the ingress router. kameo stays for actor discovery and as the reference type.
- Schedules created by a peer no longer record a protocol. Schedules saved earlier keep running.

## Non-goals

- Replacing kameo's actor discovery or its reference type.
- Unique actor ids across process restarts.
- Changing what a grant permits, quota accounting or model passes, other than removing the protocol argument.
- Requiring a sequence number on every relayed stream message.
- A Python API for editing grants or quotas.
- Removing "legacy" code paths unrelated to the mesh wire (plans, compaction ids, accounting records).

## Capabilities

### New Capabilities

- `mesh-sharing-protocol`: every mesh node enforces peer access and serves protected requests over one protocol; how a peer on another protocol is reported; how the Python and Rust entry points start a runtime.

### Modified Capabilities

- `remote-stream-relay`: the requirement that mixed-version relays keep working is removed; immediate delivery of unsequenced messages remains.

## Impact

- Depends on `reject-stale-mesh-references` being applied first: it moves session requests to the sharing protocol and replaces link-based attachment liveness, which this change deletes.
- `querymt-remote` (`kameo-mesh`): **BREAKING** public Rust API as listed above; legacy ingress and protocol negotiation removed; an in-memory access policy store added.
- `querymt-agent-runtime` (`remote`, `api`): protocol argument removed from access checks, admission, node info, scheduling and session subscriptions; kameo message registrations removed; **BREAKING** ACP wire shape of the peer access report (`status: "legacy"` removed); typeshare DTOs regenerated.
- `querymt-agent-core`: `ScheduleOrigin::Peer` loses `protocol`, `SchedulePeerProtocol` is removed (public Rust API, **BREAKING**). Stored schedule JSON needs no migration; no session DB schema change.
- `querymt-agent-sqlite`: schedule repository tests only.
- `querymt-agent` (`remote`, `dashboard-server`): facade, `qmtcode` example and tests.
- `querymt-py`: **BREAKING** behaviour of `MeshRuntime.lan()` as listed above; README and `examples/share_provider.py` updated; `examples/remote_chat.py` needs no change (design D5). `querymt-agent-py` and `querymt-mobile-ffi` are rebuilt; no API change.
- `querymt-gpui`: the peer access store and the sharing view drop the "Legacy sharing" state.
- `querymt-remote` example `share_openai` and the shared test mesh of `querymt-agent-runtime` move to a runtime with access policy.
- No change to agent TOML/JSON config, hooks, middleware or the Extism plugin contract.
- **Overlap with the in-flight change `add-mesh-peer-access`**: its requirements `mesh-peer-access / Upgraded clients can consume legacy sharing without granting access` and `mesh-peer-access / Legacy requests to upgraded hosts require Full access`, its `remote-stream-relay` delta, and its open tasks 1.5, 3.4, 6.5 and the pre-upgrade parts of 5.2 are superseded and must be removed from that change.
- `CHANGELOG.md` Unreleased entry, `docs/docs/agent/mesh.md`, `crates/py/querymt-py/README.md`.
