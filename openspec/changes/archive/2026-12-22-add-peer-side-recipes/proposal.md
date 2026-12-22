# Proposal

## Why

A model recipe (`add-model-recipes`) works only on the node that holds it. Picking one for a session on another mesh node fails with `recipe_local_only`. The usual setup is the opposite: a laptop with the Desktop, and a workstation with the GPU, the weights and the recipes that fit them. Today the laptop's user can reach the workstation's models as plain files, but not its tuned recipes, so the context size, KV cache and sampling the recipe exists for are lost, and the user has to retype them as options.

The recipe belongs where the weights are. The workstation can list its own recipes, say which are ready and which fit, and resolve one when asked to run it. No recipe document has to cross the mesh.

## What Changes

- A node lists the recipes it can run in the provider catalog it already offers to peers. Each entry names the recipe, its variants, the provider it runs on, whether its files are ready, whether it fits that node, and the model it resolves to. The node's own state and fit are computed on that node.
- The model list of a node shows the recipes of its peers under the peer's name, next to the peer's other models, with the same rows, status words and variants as a local recipe.
- Selecting a peer's recipe for a session sets the session's model to `<provider>/recipe:<id>[@variant]` on that peer. The peer resolves the recipe each time a request arrives: it checks that the files are ready and the provider supports the options, applies the recipe's options under the request's own, and runs the model.
- A peer's grant decides what a recipe may do. A recipe is listed to a peer, and run for it, only when the peer's grant covers the model the recipe resolves to; quotas count against that model.
- The agent no longer answers `recipe_local_only`. Failures a local selection reports (`recipe_unknown`, `recipe_variant_unknown`, `recipe_not_downloaded`, `recipe_not_supported`, `provider_not_trusted`) are reported for a peer's recipe too, with the node named.
- Nothing about a recipe is downloaded, added, trusted or removed on a peer from another node. Those stay with the node's own user.

## Non-goals

- Starting or cancelling a recipe download on a peer, or saving a recipe to a peer, from another node. A recipe that is not ready on the peer is listed as such and cannot be picked.
- Trusting a pinned provider build on a peer's behalf. A recipe on a host-added provider is listed only while the peer already trusts the artifact.
- Sending a recipe document from one node to another, or fetching a recipe from a peer to keep it locally (`proposal.md` of `add-model-recipes` leaves that out too).
- Recipe details, "Copy link" and "Copy as TOML" for a peer's recipe. The document lives on the peer; the picker shows the summary the peer sent.
- Changing what a peer shares for models that are not recipes.

## Capabilities

### New Capabilities

- `peer-recipes`: a node offers its recipes to peers, and runs a recipe for a peer under that peer's grant. It covers the catalog entry, resolution on the serving node, access and quota, failure reasons, and how a client shows a peer's recipes.

### Modified Capabilities

- `model-recipe-sessions`: selecting a recipe on another node no longer fails with `recipe_local_only`; the delta replaces that failure (the requirement exists once `add-model-recipes` is archived).

## Impact

- `querymt-remote` (feature `kameo-mesh`): `ProviderCatalogEntry` gains an optional recipe summary; the guarded catalog route filters recipe entries by the model they resolve to; the guarded chat route checks that model. Wire-compatible: the new field is optional and skipped when empty, and a node that predates it lists the entry as a plain model.
- `querymt-agent-runtime` (features `remote`, `api`): `AgentProviderCatalogBackend` (`agent/remote/provider_catalog_backend.rs`) adds recipe entries; `AgentConfigProviderBackend` (`agent/remote/provider_host_backend.rs`) resolves `recipe:` models; `enumerate_remote_models` (`model_registry.rs`) and `session/recipes.rs` (`SelectError::LocalOnly`) stop treating a peer's recipe as local-only. The model list answer (`ModelEntry`) already carries `recipe` and `node_id`.
- `querymt-gpui`: the picker shows a peer's recipes and disables the ones that are not ready; no download, trust or details actions for them (design D8). Reported as UI work here, in `src/ui/model_picker/recipes.rs`.
- `querymt-agent`: facade; no API of its own.
- No change to the session database, the Extism plugin contract, Python bindings or config files. ACP: `_meta.querymt.modelEntry` entries for a peer gain `recipe`; the `recipe_local_only` error is removed, which clients that matched on it must stop expecting (**BREAKING** for such clients; the Desktop does not match on it).
- Needs `add-model-recipes` archived first: this change extends its capabilities and its types.
- `CHANGELOG.md`: an entry under "Unreleased" for the mesh and ACP behavior.
