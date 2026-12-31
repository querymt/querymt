---
id: agent-profiles
title: Agent profiles
description: How named agent profiles are cataloged, validated, materialized into runtimes, hot-reloaded and bound to sessions, including provider-locked profiles.
tags: profiles, catalog, runtime, session-binding, providers, reload
knowledge_paths: ["crates/agent/src/profiles.rs", "crates/agent/src/profile_host.rs", "crates/agent-kernel/src/profile_host.rs", "crates/agent-kernel/src/extension/profile_binding.rs"]
knowledge_sources: ["crates/agent/src/profiles.rs", "crates/agent/src/profile_host.rs", "crates/agent-kernel/src/profile_host.rs", "crates/agent-kernel/src/extension/profile_binding.rs"]
---

# Agent profiles

A profile is a named agent configuration. Its body is an ordinary single-agent or quorum
TOML config (loaded by `crates/agent-config/src/config/loader.rs`); the profile layer adds
an id, catalog metadata, optional provider requirements and a per-session binding. This note
is about the profile layer only. User-facing usage is in `docs/docs/agent/profiles.md`.

## Where the code lives

The kernel holds only what runtime code needs. The object-safe `ProfileRuntimeHost` trait is in
`crates/agent-kernel/src/profile_host.rs`. The data types (`ProfileMetadata`, `ProfileSource`,
`ProfileConfigKind`, `SessionProfileBinding`, the resolved provider lock and
`ProfileRuntimeView`) are in `crates/agent-kernel/src/extension/profile_binding.rs`, and the
kernel's `ProfileHost` port (`extension/profile_host.rs`) lists profiles, builds their
runtimes and writes session bindings. The catalog types (`ProfileCatalog`, `ProfileDocument`,
`ProfileProviderMode`, `ProfileProviderRequirement`) are in `crates/agent/src/profile_host.rs`,
which also re-exports the kernel's part. The catalog implementation (`LocalProfileCatalog`,
`ProfileCatalogBuilder`) and the manager (`ProfileRuntimeManager`) are in
`crates/agent/src/profiles.rs`, because materializing a profile builds an `api::Agent`, which
the kernel crate cannot depend on. Runtime code sees a materialized profile only as a
`ProfileRuntimeView` (catalog metadata, the root `AgentRuntime` and the provider lock; delegate
runtimes are reached through `session_handle(agent_id)`). The manager attaches a mesh to its
runtimes only through the kernel's `MeshAttach` port (`set_mesh_attach`), so it has no mesh
type of its own.

## Profile file format

A profile file is a config file plus an optional top-level `[profile]` table with `id`, `name`,
`description`, `tags`, `provider_mode` and `providers` (`ProfileFileMetadata`). The config
loader removes the `profile` table before its strict deserialization
(`build_config_from_toml_value` in `crates/agent-config/src/config/loader.rs`), so catalog
metadata can never change agent behavior while every other unknown field is still rejected.
Whether a profile is `Single` or `Quorum` is inferred from the presence of `[agent]` versus
`[quorum]`/`[planner]` (`infer_config_kind_from_toml`) and re-derived from the loaded config.

## Catalog sources and listing

`ProfileSource` is `Embedded { key }` (only the `default` profile, loaded from a checked-in
file path), `EmbeddedToml { key }` (TOML compiled into the binary) or `LocalPath { path }`.
`LocalProfileCatalog::list_profiles` concatenates, in this order, the embedded default (unless
disabled), embedded TOML profiles, the default user directory (`~/.qmt/profiles` via
`default_user_profiles_dir`, unless disabled or overridden), each extra `local_dir`, and
explicit files registered with `with_explicit_profile_file`. The result is sorted by id and
`ensure_unique_profile_ids` fails the whole listing on a duplicate id, and `load_profile`
refuses an id that matches more than one entry.

`list_local_profiles` reads only `*.toml` files directly inside a directory (no recursion). A
missing directory yields no profiles; a path that is not a directory is an error. The id is
`[profile].id` or else the file stem; the name defaults to the id.
`standard_embedded_profile_catalog_builder` disables the file-path embedded default and instead
embeds `examples/confs/single_coder.toml` (id `default`) and `coder_delegate.toml`
(id `coder-delegate`) as `EmbeddedToml`, with their prompt files inlined
(`embedded_profile_config`); `embedded_coder_team_profile_toml` adds `coder_team.toml`
(id `coder-team`, needs managed worktrees) for hosts that offer it (qmtcode does, mobile does
not).

## Fingerprints

Local profiles carry a fingerprint, a 16-hex-digit hash of file content, size and
modification time (`profile_file_fingerprint`). Embedded profiles have none. The fingerprint is
only used to detect that a profile changed (reload) and is stored in a session's binding; it
is not a content-addressed identity.

## Provider modes and locks

`provider_mode` is `legacy` (default), `overlay` or `locked`. `providers` maps a logical
provider name to a requirement: an `oci://` artifact pinned to an `@sha256:` digest (64 hex
digits), a `factory`, a `kind` of `native` or `wasm`, and optional `plugin_api`, `features`
and `signer`. `validate_profile_provider_requirements` checks only the shape of these
requirements, at load time. The artifact check is `ProviderConfig::parse_pinned_reference`
(`querymt`), the same check recipe pins use; it also rejects an image with an empty path
segment (`ghcr.io/@sha256:…`). The `factory` may name a provider type with a build
(`<base>+<build>`, such as `llama_cpp+probe`), which works in a pin and in the resolved lock.
Entries the profile provisions keep the default signature policy (the host's signer); only
`signer` in the requirement changes whose signature is checked.

At materialization (`build_profile_runtime`), `legacy` uses the shared global plugin registry
unchanged. `overlay` and `locked` build a profile-specific registry
(`provision_profile_registry`): the declared providers, plus for `overlay` the global
providers the profile did not override. Declared entries are `locked`, which turns off mesh
fallback for the whole registry. `resolved_profile_provider_lock` then records a `sha256:`
digest over the canonical JSON of the resolved providers.

Whether the agent only uses providers the profile provides is checked against that
registry, because that registry is what resolves every model at run time.
`build_profile_runtime` opts the builder in with `with_profile_provider_check(provider_mode)`;
`AgentBuilder::build` then calls `ensure_profile_providers_resolvable` once the registry exists
and the dotagents model preset step has run, before anything starts. The references come from
the lowered builder, so `[agent]`, `[quorum]` and every delegate are covered by one list: the
root's model (`agent.provider` / `planner.provider`) and its compaction provider, each
delegate's provider and compaction provider (named `delegate '<id>' ...`), and the provider of
an enabled delegation summarizer (`non_root_model_references`, which counts the summarizer only
when the runtime delegates). A dotagents model preset that applies has already checked its
provider against the same registry and replaced the root model, so the root model is checked
only when no preset applied. A delegate with `peer` is refused too (`peer_delegate_ids`, again
only when delegating), since pinned providers never run on the mesh. `locked` profiles are
always checked; `overlay` profiles when a declared provider pinned their registry (it no longer
allows remote fallback); `legacy` profiles never (they resolve lazily and may fall back to the
mesh). The error therefore surfaces on the first `runtime_for_profile`, not in `load_profile`.

## Materialization and the runtime manager

`ProfileRuntimeManager::runtime_for_profile` caches one `ProfileRuntime` per profile id.
Concurrent first requests share a per-id `OnceCell` in `building_runtimes`, and startup runs
outside the cache lock so unrelated cached profiles are never blocked. Every runtime is built by
`build_profile_runtime` through `Agent::builder_from_config_value(config, dotagents_workspace)`,
which dispatches a single-agent config to `Agent::builder_from_config_with_dotagents` and lowers
a quorum with `Agent::lower_quorum_config` (plus `with_dotagents_workspace`). The builder then
gets `with_profile_id(id)`, the provider check for the profile's mode
(`with_profile_provider_check`), the manager's shared OAuth MCP servers
(`with_shared_oauth_servers`), the application's non-owning global service registry handle when
the host supplied one (`with_global_services`) and the manager's shared `AgentInfra` (with the
profile-specific plugin registry for `overlay` / `locked`). Before any runtime is returned or built, the shared
OAuth server list is filled once, so a session resumed with another profile's connector can be
checked against it.

A runtime is only published if neither shutdown nor a reload happened while it was being
built. The manager's `generation` counter is read before the build and compared after; on a
mismatch the freshly built runtime is shut down and the build restarts.

## Reload

`reload_profiles` re-lists the catalog, bumps `generation`, moves the active profile to the
first listed profile (or `default`) if it vanished, and shuts down cached runtimes whose
fingerprint differs from the catalog's. Unchanged runtimes stay running. A failed re-list
leaves the cache untouched (`reload_profiles_logged` only warns). In-flight builds are dropped
(`building_runtimes` is cleared), and once the OAuth server list has been read it is re-read,
because the declarations may have changed. `start_profile_watcher`
watches the catalog's `watch_roots` and reloads on create, remove or non-access-time modify
events for `.toml` files.

## Session binding

A `SessionProfileBinding` records which profile (and, for delegated sessions, which `agent_id`)
owns a session, plus the profile fingerprint, source, config kind and provider lock. Resume and
routing code uses it to find the right runtime.

`session_binding` checks the in-memory map, then the persisted runtime binding in the session
store. It returns `None` (and warns) when the bound profile cannot be built, and also refuses
to resume when the stored provider lock digest differs from the current runtime's, so a session
is never silently continued on different provider artifacts.

`adopt_unbound_session` gives a session without a usable binding one: sessions with a
persisted binding to a profile that is still listed are left alone (a profile that merely
fails to load surfaces its error rather than being re-routed); otherwise the session is bound
to the embedded `default` profile if it is listed, else to the active profile.

## Invariants

- The `[profile]` table never reaches runtime config deserialization.
- Profile ids are unique across all catalog sources.
- A locked profile cannot start while any root, delegate, compaction or summary provider is
  undeclared or a delegate routes to a mesh peer, and provider artifacts must be digest-pinned
  `oci://` references.
- A session is never resumed under a different provider lock than it was created with.
- A reload shuts down only runtimes whose fingerprint changed.

Source: `crates/agent/src/profiles.rs`, `crates/agent/src/profile_host.rs`,
`crates/agent-kernel/src/profile_host.rs`, `crates/agent-kernel/src/extension/profile_binding.rs`,
`crates/agent-config/src/config/loader.rs`.
