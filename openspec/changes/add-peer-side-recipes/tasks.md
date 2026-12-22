# Tasks

Packages (DEV-1): `querymt-agent-runtime` no longer exists. Group 2 lands in `querymt-agent-mesh` (catalog backend, host backend) and `querymt-agent-providers` (recipe service, model inventory), with ports in `querymt-agent-kernel` and plain data in `querymt-agent-protocol-types`; 3.1 in `querymt-agent-mesh` (`model_enumerator.rs`); 3.2 in `querymt-agent-providers` (`ext_recipes.rs`) and `querymt-agent-mesh` (`mesh_provider.rs`). `AgentError::RecipeRejected` below is `AgentError::ModelSelectionRejected` (DEV-8).

## 1. Wire type and catalog filter (`querymt-remote`, feature `kameo-mesh`)

- [x] 1.1 Add `PeerRecipe` and `ProviderCatalogEntry.recipe` (`#[serde(default, skip_serializing_if)]`) in `provider_catalog.rs`; verify a round trip through `rmp_serde::to_vec_named` keeps it, an entry encoded without the key decodes with `recipe: None`, and an old-shape entry (struct without the field) decodes a new entry.
- [x] 1.2 Make `catalog_entry_allowed` and `catalog_reply_allowed` (`provider_share/guarded.rs`) judge a recipe entry by `resolves_to`; verify guarded-route tests for Full, a Custom grant listing the weights, one listing only `recipe:` ids (not offered) and one not listing the provider.
- [x] 1.3 Add `RemoteProviderBackend::resolve_model` with an identity default and call it before `build_request`, `authorize` and `access` in `chat`, `contract` and the stream route; verify with a backend that rewrites the model that the grant and the quota see the rewritten model and a model pass is checked for the named one.

## 2. Serving node (`querymt-agent-runtime`, features `remote`, `api`)

- [x] 2.1 Pin today's behavior: a test that the catalog `AgentProviderCatalogBackend::snapshot` returns lists the node's models and no recipe entry, and note the result in `design.md` D4 if it differs from `add-model-recipes`.
- [x] 2.2 Keep a cached recipe-entry list in the model inventory, built by the refresh that builds the local snapshot from `RecipeService::entries`, and refreshed on recipe add, remove and download end or cancel; verify a download that completes flips the entry from not ready to ready without a restart.
- [x] 2.3 Append the recipe entries (with `PeerRecipe`, `context_tokens` and `resolves_to`) to `AgentProviderCatalogBackend::snapshot`, omitting recipes whose provider is host-added and untrusted or not loaded on the node (DEV-4) or whose type no configured provider has; verify the three scenarios of "A node offers its recipes to peers" and "Pinned artifact that is not trusted".
- [x] 2.3a Verify the entry state and fit are the node's own: a recipe cached only on the serving node reads ready, and a 48 GB recipe on a node with less GPU memory (the test fixture has 16 GB) reads "does not fit" with the node's reason.
- [x] 2.4 Implement `resolve_model` in `AgentConfigProviderBackend` (`provider_host_backend.rs`): replace `recipe:<id>[@variant]` by the recipe's model and options with the request's params over them, through the same code a local selection uses so the provider cache key is the same; verify the "Chat with a peer's recipe", "Variant on the peer" and "Recipe edited on the peer" scenarios, and that a model that is not `recipe:` is untouched.
- [x] 2.5 Report resolution failures as `RemoteProviderHostError` codes (`recipe_unknown`, `recipe_variant_unknown`, `recipe_not_downloaded`, `recipe_not_supported`, `provider_not_trusted`) with their detail; verify one test per code, and that nothing is downloaded, fetched or loaded on any of them.
- [x] 2.6 Verify nothing from another node can add, remove, download, trust or cancel: a test that lists the mesh-facing handlers and finds no recipe-management route, and that a `recipe:` request for a missing file starts no download.

## 3. Requesting node (`querymt-agent-runtime`)

- [x] 3.1 Map a peer's recipe entry to a `ModelEntry` with `recipe: Some(RecipeSummary)` in `enumerate_remote_models` (`model_registry.rs`), with the peer's state, fit, support and variants; verify the mapping of a peer's catalog (`entries_of_snapshot`), including an older peer that sends none. The mapping test does not cover the live fetch: the model list is served by `MeshModelSource`, which dropped the recipe until the two-node test of 3.4 found it (DEV-10).
- [x] 3.2 Replace `SelectError::LocalOnly` in `session/recipes.rs`: for a named node ask that peer for a fresh catalog, refuse with the same errors naming the node, else set the model and `provider_node_id` (the context limit comes from the peer's provider contract, D5/DEV-7); verify "Recipe on another node", "Recipe on another node that is not ready there" and "Recipe removed on the peer after it was listed". Remove `recipe_local_only` and its test.
- [x] 3.3 Map the peer's recipe error codes (task 2.5) to `AgentError::RecipeRejected` data with the node named; verify a prompt on a session whose recipe was removed on the peer reports `recipe_unknown` naming it (DEV-11: verified in two halves, the kernel mapping with a typed provider error in `session_actor.rs` and the peer's `recipe_unknown` reaching A's provider build in `provider_routing_tests.rs`; the prompt-time data names the node by `node`, its ID).
- [x] 3.4 End-to-end across two nodes, in two processes since Kameo allows one mesh per process (`a_session_runs_a_recipe_of_another_node` in `querymt-agent`: live catalog, selection in a session, prompt, quota, reported window; A's own `temperature` over the recipe's is checked by the loopback test of `provider_routing_tests.rs`): peer B has a ready recipe, node A selects it and prompts, and B ran the recipe's model with the recipe's options and A's `temperature`; verify with a recording provider on B, and that B's grant quota counted the resolved model. Also verify the window (DEV-7): with a recipe on B that sets `context_tokens`, the context limit A's session reports after the first prompt equals that window (it reaches A through B's provider contract; DEV-11: checked on the provider contract A's session builds from, `ProviderSnapshot::remote`). The quota check swaps the test mesh's self grant for a Custom one listing the recipe's weights and restores it (DEV-12: relies on nextest's process per test, as every `t-` alias and CI use).

## 4. Picker (`querymt-gpui`)

- [x] 4.1 Show a peer's recipe rows with the node's name, title, status, variants, state and fit as sent (`src/ui/model_picker/recipes.rs`, `recipe_row`); key rows by node and id so the same id on two nodes gives two rows. Verify with a gpui test that both rows are listed and each picks its own node.
- [x] 4.2 A peer's recipe row has `RecipeSummary.origin = "peer"` and no file, repository or size (DEV-9): treat it as read-only. Make a peer's recipe that is not ready read `Not downloaded on <node>`, not selectable, with no download, cancel, trust, details, link or TOML actions and no color-only state; verify with tests of the row, of Enter and of the keyboard path.
- [ ] 4.3 Review the new rows against the Design Guides checklist, in a light and a dark theme and at the minimum window width, and record the result in the pull request.

## 5. Documentation and compatibility

- [x] 5.1 Document recipes on peers in `docs/docs/core/recipes.md` (what a peer shows, how grants apply, no remote download) and the mesh catalog entry in the mesh sharing docs; add the "Unreleased" entry to `CHANGELOG.md` marking the removed `recipe_local_only` as **BREAKING** for clients that matched it. Verify `zensical build -f docs/mkdocs.yml` (the docs toolchain in `docs/requirements.txt`, DEV-13) and the documented commands.
- [ ] 5.2 Verify compatibility with a build from before this change: a new node's catalog is read by an old node (recipe rows appear as plain models; selecting one is refused, since that needs an upgraded requesting agent), and a new node reads an old node's catalog (no recipe rows). Record how it was run.
- [x] 5.3 Run the `t-` and `cl-` aliases of every package this group changed (`.cargo/config.toml`), `cargo nextest run -p querymt-remote --all-features`, `cargo t-agent --no-run` and `cargo t-gpui`, and fix what they report.

## Workflow follow-up

- Archive `add-model-recipes` first: this change modifies `model-recipe-sessions`, which only exists once that change is archived (`openspec validate` reports that now as information, not as an error).
- Archive this change after the review requirements are satisfied, then verify the archived specs.
