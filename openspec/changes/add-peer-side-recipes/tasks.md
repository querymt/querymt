# Tasks

## 1. Wire type and catalog filter (`querymt-remote`, feature `kameo-mesh`)

- [ ] 1.1 Add `PeerRecipe` and `ProviderCatalogEntry.recipe` (`#[serde(default, skip_serializing_if)]`) in `provider_catalog.rs`; verify a round trip through `rmp_serde::to_vec_named` keeps it, an entry encoded without the key decodes with `recipe: None`, and an old-shape entry (struct without the field) decodes a new entry.
- [ ] 1.2 Make `catalog_entry_allowed` and `catalog_reply_allowed` (`provider_share/guarded.rs`) judge a recipe entry by `resolves_to`; verify guarded-route tests for Full, a Custom grant listing the weights, one listing only `recipe:` ids (not offered) and one not listing the provider.
- [ ] 1.3 Add `RemoteProviderBackend::resolve_model` with an identity default and call it before `build_request`, `authorize` and `access` in `chat`, `contract` and the stream route; verify with a backend that rewrites the model that the grant and the quota see the rewritten model and a model pass is checked for the named one.

## 2. Serving node (`querymt-agent-runtime`, features `remote`, `api`)

- [ ] 2.1 Pin today's behavior: a test that the catalog `AgentProviderCatalogBackend::snapshot` returns lists the node's models and no recipe entry, and note the result in `design.md` D4 if it differs from `add-model-recipes`.
- [ ] 2.2 Keep a cached recipe-entry list in the model inventory, built by the refresh that builds the local snapshot from `RecipeService::entries`, and refreshed on recipe add, remove and download end or cancel; verify a download that completes flips the entry from not ready to ready without a restart.
- [ ] 2.3 Append the recipe entries (with `PeerRecipe`, `context_tokens` and `resolves_to`) to `AgentProviderCatalogBackend::snapshot`, omitting recipes whose provider is host-added and untrusted or whose type no configured provider has; verify the three scenarios of "A node offers its recipes to peers" and "Pinned artifact that is not trusted".
- [ ] 2.3a Verify the entry state and fit are the node's own: a recipe cached only on the serving node reads ready, and a 48 GB recipe on a 24 GB node reads "does not fit" with the node's reason.
- [ ] 2.4 Implement `resolve_model` in `AgentConfigProviderBackend` (`provider_host_backend.rs`): replace `recipe:<id>[@variant]` by the recipe's model and options with the request's params over them, through the same code a local selection uses so the provider cache key is the same; verify the "Chat with a peer's recipe", "Variant on the peer" and "Recipe edited on the peer" scenarios, and that a model that is not `recipe:` is untouched.
- [ ] 2.5 Report resolution failures as `RemoteProviderHostError` codes (`recipe_unknown`, `recipe_variant_unknown`, `recipe_not_downloaded`, `recipe_not_supported`, `provider_not_trusted`) with their detail; verify one test per code, and that nothing is downloaded, fetched or loaded on any of them.
- [ ] 2.6 Verify nothing from another node can add, remove, download, trust or cancel: a test that lists the mesh-facing handlers and finds no recipe-management route, and that a `recipe:` request for a missing file starts no download.

## 3. Requesting node (`querymt-agent-runtime`)

- [ ] 3.1 Map a peer's recipe entry to a `ModelEntry` with `recipe: Some(RecipeSummary)` in `enumerate_remote_models` (`model_registry.rs`), with the peer's state, fit, support and variants; verify with a stub peer, including an older peer that sends none.
- [ ] 3.2 Replace `SelectError::LocalOnly` in `session/recipes.rs`: for a named node ask that peer for a fresh catalog, refuse with the same errors naming the node, else set the model, `provider_node_id` and the context limit; verify "Recipe on another node", "Recipe on another node that is not ready there" and "Recipe removed on the peer after it was listed". Remove `recipe_local_only` and its test.
- [ ] 3.3 Map the peer's recipe error codes (task 2.5) to `AgentError::RecipeRejected` data with the node named; verify a prompt on a session whose recipe was removed on the peer reports `recipe_unknown` naming it.
- [ ] 3.4 End-to-end across two in-process nodes (the existing mesh test fixtures): peer B has a ready recipe, node A selects it and prompts, and B ran the recipe's model with the recipe's options and A's `temperature`; verify with a recording provider on B, and that B's grant quota counted the resolved model.

## 4. Picker (`querymt-gpui`)

- [ ] 4.1 Show a peer's recipe rows with the node's name, title, status, variants, state and fit as sent (`src/ui/model_picker/recipes.rs`, `recipe_row`); key rows by node and id so the same id on two nodes gives two rows. Verify with a gpui test that both rows are listed and each picks its own node.
- [ ] 4.2 Make a peer's recipe that is not ready read `Not downloaded on <node>`, not selectable, with no download, cancel, trust, details, link or TOML actions and no color-only state; verify with tests of the row, of Enter and of the keyboard path.
- [ ] 4.3 Review the new rows against the Design Guides checklist, in a light and a dark theme and at the minimum window width, and record the result in the pull request.

## 5. Documentation and compatibility

- [ ] 5.1 Document recipes on peers in `docs/docs/core/recipes.md` (what a peer shows, how grants apply, no remote download) and the mesh catalog entry in the mesh sharing docs; add the "Unreleased" entry to `CHANGELOG.md` marking the removed `recipe_local_only` as **BREAKING** for clients that matched it. Verify `mkdocs build` and the documented commands.
- [ ] 5.2 Verify compatibility with a build from before this change: a new node's catalog is read by an old node (recipe rows appear as plain models and run), and a new node reads an old node's catalog (no recipe rows). Record how it was run.
- [ ] 5.3 Run the `t-` and `cl-` aliases of every package this group changed (`.cargo/config.toml`), `cargo nextest run -p querymt-remote --all-features`, `cargo t-agent --no-run` and `cargo t-gpui`, and fix what they report.

## Workflow follow-up

- Archive `add-model-recipes` first: this change modifies `model-recipe-sessions`, which only exists once that change is archived (`openspec validate` reports that now as information, not as an error).
- Archive this change after the review requirements are satisfied, then verify the archived specs.
