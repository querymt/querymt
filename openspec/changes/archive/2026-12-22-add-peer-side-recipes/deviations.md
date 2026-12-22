# Deviations

## DEV-1: Package names in tasks.md are stale (runtime split)
- Ref: tasks.md groups 2 and 3 (`querymt-agent-runtime`), design D4/D5
- Planned: serving node and requesting node work in `querymt-agent-runtime`.
- Implemented: after `split-runtime-into-kernel-and-extensions` the work is in `querymt-agent-mesh` (catalog backend, host backend, `enumerate_remote_models`, `MeshRoute`), `querymt-agent-providers` (recipe service, model inventory, model selection port), `querymt-agent-kernel` (ports) and `querymt-agent-protocol-types` (plain data). Task 2.x: `querymt-agent-mesh` + `querymt-agent-providers`; 3.1: `querymt-agent-mesh` (`model_enumerator.rs`); 3.2: `querymt-agent-providers` (`ext_recipes.rs`, the `ModelSelection` port) + `querymt-agent-mesh` (`mesh_provider.rs`).
- Why: the crate no longer exists.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: Package names only; no requirement or decision depends on them. tasks.md now carries the package mapping at its top.

## DEV-2: Seam between the mesh and the recipe service
- Ref: design D3, D4; tasks 2.2, 2.3, 2.4
- Planned: `AgentConfigProviderBackend` and `AgentProviderCatalogBackend` read `RecipeService` and the inventory directly.
- Implemented: `querymt-agent-mesh` only dev-depends on `querymt-agent-providers`, so the existing kernel port `LocalModels` (already handed to the mesh through `AgentRuntime::local_models`) gained two defaulted methods: `local_recipe_offers_blocking() -> Vec<RecipeOffer>` and `resolve_peer_recipe(provider, model) -> Result<Option<LLMParams>, AgentError>` (the recipe's options with the model it runs). `RecipeOffer` is plain data in `querymt-agent-protocol-types`. The inventory caches the offers in `LocalCatalog.recipe_offers`, built by the same refresh as the local models (D4). `ProviderRoute` gained a defaulted `check_peer_recipe` (D5, selection on the requesting node). Options considered: a new port trait (more surface), a new crate edge (heavier). `provider_backend_from_config` is unchanged (no recipes); production uses the new `provider_backend_with_models`.
- Why: follows the split change's port pattern, no new crate edge.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: The port seam keeps D3/D4 behavior (resolution on the serving node through the same recipe service, offers cached by the local refresh) without a new crate edge. Recorded as an as-built note under D3 and D4 in design.md.

## DEV-3: Recipe failure detail on the wire rides in `error_type`
- Ref: design D6, task 2.5
- Planned: `RemoteProviderHostError` with a code and the recipe's detail.
- Implemented: no new enum variant (an old requesting node could not decode it). `RemoteProviderHostError::recipe(code, message, detail)` builds an ordinary provider failure whose `code` is the recipe code and whose `error_type` carries the detail JSON; `peer_recipe_failure(&LLMError)` reads it back. Round trip tested over `to_vec_named`. Extra code `provider_unavailable` (pinned build not loaded) is passed through as well.
- Why: wire compatibility with nodes that predate this change.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: It is still a `RemoteProviderHostError` with the code and the detail (D6); only the encoding differs, for old-node compatibility. Recorded under D6 in design.md.

## DEV-4: Peer requests never load a pinned provider build
- Ref: spec "Nothing is downloaded or changed on a peer"; "A host-added provider's recipe is offered only while trusted"
- Planned: recipes on host-added providers are offered while the pin is trusted.
- Implemented: such a recipe is offered only while the pin is trusted AND the build is already loaded on the node; a request for one whose build is not loaded fails with `provider_unavailable` instead of fetching/loading it (`RecipeService::provider_for_peer`). A trusted but not yet loaded pin is therefore not offered until the node's own user selects or downloads it.
- Why: the spec forbids fetching or loading a provider artifact on a peer's behalf; a local selection would load it.
- Contradicts a requirement or design decision: no (stricter than the offer scenario, consistent with the non-goals)
- Status: accepted
- Ruling: The spec's "offered only while the node trusts the pinned artifact" is a necessary condition, not a sufficient one, and "Nothing is downloaded or changed on a peer" forbids loading a provider artifact for a peer, so offering an unloaded build would promise a request the node must refuse. Recorded under D4 in design.md and in task 2.3.

## DEV-5: A recipe entry advertises the model it resolves to
- Ref: task 1.3, `MeteredAccess::check_grant`
- Planned: grant and quota see the resolved model.
- Implemented: the direct access also requires the model to be in the node's catalog; a recipe's weights may not be listed as a model, so `check_grant` accepts a model that a recipe entry of the same provider resolves to (`ProviderCatalogEntry::grant_model`). The grant must still cover the model.
- Why: otherwise a ready recipe whose weights are not a listed model would be offered but refused.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: Reviewer correction applied: as submitted, any recipe entry, ready or not, admitted its `resolves_to` as a directly requestable model, and its `recipe:` id matched as a model too. A peer could then chat with the weights of a recipe whose files are missing, and the llama_cpp build would download them (it fetches `hf:` models on build), which widened access and broke "Nothing is downloaded on a peer". `MeteredAccess::check_grant` (`crates/querymt-remote/src/metered_provider.rs`) now admits a recipe entry's model only while the recipe is ready and never its id. Tests: `the_weights_of_a_recipe_that_is_not_ready_are_not_shared_by_name` and `a_recipe_id_is_not_a_model_a_full_grant_reaches_by_name`. The grant is still judged against the resolved model, so a Custom model list cannot be bypassed. Recorded under D3 in design.md. Later narrowed: a recipe entry admits its model only when the request named the recipe, since a request for the bare weights skips the live file check and a stale offer could start a download (`the_weights_of_a_recipe_are_not_shared_by_name`).

## DEV-6: Information-leak guard when a recipe does not resolve
- Ref: design D3
- Planned: resolve first, then grant.
- Implemented: when `resolve_model` fails, the sender gets the recipe's reason only if its grant reaches the provider at all (`PeerGrant::allows_provider`); otherwise the ordinary access denial.
- Why: do not tell a sender outside the grant which recipes exist.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: Reviewer correction applied: the guard ran only after `resolve_model` had failed, so resolution (which can load a configured provider through `RecipeService::configured_provider` -> `registry.get`) ran for a sender whose grant does not reach the provider, contrary to the scenario "Provider outside the grant ... nothing is loaded". `GuardedProvider::build_request` now refuses such a sender before resolving, using the admission grant `MeteredAccess::direct` already uses. The test `a_recipe_that_does_not_resolve_tells_only_a_sender_that_reaches_the_provider` now asserts that nothing was resolved or built. Recorded under D3 in design.md.

## DEV-7: Session context limit of a peer's recipe (D5) not set at selection
- Ref: design D5 ("The recipe's `context_tokens` becomes the session's context limit"), task 3.2
- Planned: selection records the offered `context_tokens` as the session's context limit.
- Implemented: not done. `context_tokens` is carried in the catalog entry (`PeerRecipe`) but the kernel derives the session's context limit from `get_model_info(provider, model)` and the provider's contract; adding a per-binding limit needs a kernel change to `ModelBinding`/`SessionControlState`/`ProviderChanged`. The peer's real window still reaches the session through the provider contract (`capabilities.context_window`) on the first prompt (not verified end to end).
- Why: out of budget; invasive kernel change. Options: (a) extend `ModelBinding` with `context_limit` and emit it in `ProviderChanged`; (b) accept the contract's window.
- Contradicts a requirement or design decision: yes (D5, partially)
- Status: accepted
- Ruling: It contradicted D5 ("The recipe's `context_tokens` becomes the session's context limit"), so it was put to the user with two options: (a) add a `context_limit` to `ModelBinding`, emit it in `ProviderChanged` and set it at selection; (b) amend D5 to take the window from the peer's provider contract and add an end-to-end check to 3.4. User's decision: "**(b) Amend D5.**" Applied: design.md D5 now takes the session's context limit from the peer's provider contract (the peer's contract route resolves the recipe and builds with its `n_ctx`, which llama_cpp reports as `context_window`), as for a local recipe; `context_tokens` stays in the catalog entry for display; the matching risk line is updated. No spec requirement or scenario set the limit from `context_tokens` (the `peer-recipes` spec only requires the entry to carry the window), so the specs are unchanged. Task 3.2 no longer sets a limit at selection and is ticked; task 3.4 gained the end-to-end check that A's session reports B's recipe window after the first prompt.

## DEV-8: Stale name `AgentError::RecipeRejected`
- Ref: task 3.3, design D6
- Planned: map peer codes to `AgentError::RecipeRejected` data.
- Implemented: the type is `AgentError::ModelSelectionRejected { message, data }` in the current tree; selection-time rejections (3.2) use it with `node`/`node_label` added to `data`.
- Why: stale name.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: A stale type name. tasks.md and design.md D6 now name `AgentError::ModelSelectionRejected`.

## DEV-9: Row origin of a peer's recipe
- Ref: task 3.1
- Planned: `RecipeSummary` of the peer's entry.
- Implemented: `RecipeSummary.origin` is `"peer"` (the wire entry carries no origin), `model_file`/`model_repo` empty, `size_bytes` None, `caveat_count` 0. The picker (group 4) must treat `origin = "peer"` rows as read-only.
- Why: the entry holds no document by design (D2).
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: D2 puts no document on the wire, so the peer row cannot carry a file, a repository, a size or an origin. The spec asks for title, status, variants, state and fit, which the row has. Task 4.2 now says the picker treats `origin = "peer"` as read-only.

## DEV-10: 3.1 verified with the pure mapping, not a live stub peer
- Ref: task 3.1 ("verify with a stub peer")
- Implemented: `entries_of_snapshot` (the mapping) is unit-tested with new-shape and older-peer (no recipe) catalogs; the fetching half of `enumerate_remote_models` is unchanged code moved into `peer_catalog`.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: Corrected. The loopback test of 3.4 did not cover the live fetch, and the model list (`querymt/models`) is not served by `enumerate_remote_models` but by `MeshModelSource`, which mapped the entries itself and dropped `recipe`: a peer's recipes were listed as plain catalog models without state, support or variants. `MeshModelSource` now uses `entries_of_snapshot`, `ModelSource` lists `ModelEntry` itself (the kernel's copy of it, `SourcedModel`, is gone), and `a_session_runs_a_recipe_of_another_node` covers the fetch between two processes.

## DEV-11: Prompt-time recipe failure and window verified in two halves; node named by id
- Ref: tasks 3.3, 3.4; design D5, D6
- Planned: (3.3) a prompt on a session whose recipe was removed on the peer reports `recipe_unknown` naming the node; (3.4) the context limit A's session reports after the first prompt equals the recipe's window; the failure data adds the node's name.
- Implemented: the mapping lives in the kernel (`provider_failure_from_execution_error` in `session_actor.rs`, with the session's `provider_node_id`): a `peer_recipe_failure` of the turn's provider error becomes `AgentError::ModelSelectionRejected` with the peer's `error` code and detail and `node` (the node id; the message says `(on node <id>)`). It is tested there with a typed provider error (`a_peer_recipe_failure_is_a_model_selection_rejection_naming_the_node`); the mesh half (`a_recipe_removed_on_the_peer_fails_with_the_peers_code`, `provider_routing_tests.rs`) shows that the peer's `recipe_unknown` reaches A's provider build through the real guarded route. The window is checked on the provider A's session would use (`ProviderSnapshot::remote`, i.e. B's contract: `capabilities().context_window == 65536`, the recipe's `n_ctx`), not through a running session actor. `node_label` is not added at prompt time: the kernel has no label lookup (the selection-time errors of 3.2 do carry it).
- Why: the test mesh is one loopback node (no session actor on A can target a remote `provider_node_id` that is not its own: a node equal to the local peer id uses the local factory), and a session-level test would need a second mesh in the process.
- Contradicts a requirement or design decision: no (the error names the node by id; the label is display only)
- Status: accepted
- Options: (a) accept; (b) add a label lookup port to the kernel and put `node_label` in the prompt-time data; (c) a session-level test with two processes.
- Ruling: (a). The spec asks that the error "SHALL name the node": `node` (the peer ID, the key every mesh API and the model list's `node_id` use) and the message `(on node <id>)` do; the scenario "Recipe removed on the peer" requires `recipe_unknown` naming B, which holds. D6's "adds the node's name" is met by the id; a label lookup port in the kernel for display only is not worth its surface, since a client already has the label on the model list entry of that `node_id`. The two halves join on code the reviewer read: `resolve_model` in `execution/stage.rs` converts the session's provider build error with the same `LLMError::from` the mesh test uses, wraps it in `TurnError::Provider`, and the recipe failure is `InvalidRequest` (not retried); `provider_failure_from_execution_error` then maps it with the session's `provider_node_id`. The window check on `ProviderSnapshot::remote` is the provider the session takes its window from. Recorded under D6 in design.md and in the Verify lines of tasks 3.3 and 3.4; `docs/docs/core/recipes.md` now says the prompt's error carries `node`.
- Update: option (c) is done for selection, the prompt and the reported window (`a_session_runs_a_recipe_of_another_node`). The prompt-time failure of a removed recipe is still tested in two halves.

## DEV-12: Test fixture grant swapped to Custom for the quota check
- Ref: task 3.4
- Implemented: `ProviderHostFixture::registered` (agent-mesh `test_helpers.rs`) now serves a recording `llama_cpp`, a stub of the node's recipes and a catalog offering a ready recipe `r`; the quota test replaces the test mesh's self grant (Full, never metered) by a Custom grant listing only `hf:o/r:m.gguf` and puts it back to Full at the end.
- Why: a Full grant has no quota, and a recipe must be covered by the weights in the grant to be quota-counted; this also exercises the "Custom grant that lists the model" scenario end to end.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: Not a CI flake risk. Every `t-` alias and the CI test jobs (`test-agent.yml`, `--profile ci`) run nextest, which runs each test in its own process, so the swapped grant is only seen by this test; the repository already relies on that for process-wide state (`control/mesh.rs` sets `QMT_CONFIG_DIR`, `mesh_state.rs` changes the working directory). The access store is mesh-wide and kameo allows one mesh per process, so a stronger isolation would need a second process; it is not worth it for a test-only path. Under plain `cargo test` the swap could deny filesystem or shell to a concurrent loopback test for the test's duration; that runner is not used here. Recorded in the Verify line of task 3.4.

## DEV-13: Docs built with `zensical`, not `mkdocs`
- Ref: task 5.1 ("Verify `mkdocs build`")
- Implemented: `docs/requirements.txt` lists `zensical`, not `mkdocs`, so the docs were built with `zensical build -f docs/mkdocs.yml` in a venv (result: "No issues found"). No command was added to the docs, so there is nothing else to run.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: `zensical` is the project's docs toolchain (`docs/requirements.txt`, installed by `publish-docs.yml`) and reads `mkdocs.yml`; the task's `mkdocs build` was a stale tool name. Reviewer reran the build after its docs edit: "No issues found". Task 5.1's Verify line now names `zensical build -f docs/mkdocs.yml`.

## DEV-14: A peer's request loads no provider; the grant is judged by the catalog entry
- Ref: spec "Nothing is downloaded or changed on a peer"; design D3; DEV-4, DEV-6
- Planned: a peer's request may load a configured provider (`registry.get`), after the grant was judged by a model looked up for that purpose.
- Implemented: `RecipeService::provider_for_peer` uses loaded providers only, configured or pinned; a configured one that is not loaded fails with `provider_unavailable` and `provider`. `registry.get` could pull an `oci://` artifact for a peer. Recipes are offered only on loaded providers, so no offered recipe is lost. `GuardedProvider::build_request` judges the grant by the node's own catalog entry of the recipe (`resolves_to`) before it resolves the name, so the kernel port and the backend trait need no method for it. A recipe that is not in the catalog (removed, or not offered) has no entry to judge: a sender whose grant reaches the provider is told why it does not resolve, as the scenario "Recipe removed on the peer" requires.
- Contradicts a requirement or design decision: no
- Status: open for review

## DEV-15: Kernel line budget raised by 42
- Ref: `scripts/agent-kernel-allowance.json` (`production_lines` 49780 to 49822)
- Implemented: the ports of this change (`LocalModels::local_recipe_offers_blocking`, `LocalModels::resolve_peer_recipe`, `ProviderRoute::check_peer_recipe`) and the mapping of a peer's recipe failure to `AgentError::ModelSelectionRejected` in `session_actor.rs` are in the kernel, because the mesh and the providers packages cannot depend on each other (DEV-2, DEV-11). `SourcedModel`, `PeerRecipeResolution` and `LocalModels::peer_recipe_model` were removed to keep the raise small (83 lines).
- Contradicts a requirement or design decision: no
- Status: open for review

## DEV-16: The grant is judged by the live recipe, the catalog only at admission
- Ref: design D3; replaces the catalog-based check of DEV-14
- Implemented: `RemoteProviderBackend::resolve_model` fails with `ModelNotResolved { model, error }`, and `GuardedProvider::build_request` answers `mesh_access_denied` when the grant does not cover `model`. The catalog could describe the recipe before an edit, or be empty during a refresh. A recipe that does not exist has no model, and `recipe_unknown` is told to a sender whose grant reaches the provider, as before. `MeteredAccess::direct` asks the catalog once; the later checks read the grant only, and `invalidate_local` keeps the last catalog until the refresh ends.
- Why: a refresh refused running requests, also after their quota was settled. The user decided that un-sharing a model does not stop a running request.
- Contradicts a requirement or design decision: no
- Status: open for review

## DEV-17: A peer's build opens cached files by path
- Ref: spec "Nothing is downloaded or changed on a peer"
- Implemented: `RecipeService::resolve_for_peer` replaces every file reference in the options by its path in the cache (the parts of a split model from one snapshot), and the host passes the model's path as the `model` option while grant, quota and provider reuse keep the `hf:` name. Without a projector in the recipe, the one cached in the same snapshot is used, else `text_only` is set, which also keeps the load apart from one of the node's own user.
- Why: an unpinned file or an unnamed projector made the provider ask Hugging Face and possibly download.
- Trade-off: a model without a cached projector is loaded again when the node's user and a peer alternate on it.
- Contradicts a requirement or design decision: no
- Status: open for review

## DEV-18: A model pass for a recipe follows the recipe
- Ref: design D3 ("a pass is verified for the name the sender gave"); spec "Recipe edited on the peer"
- Implemented: no change of the pass. It names `recipe:<id>`, so within its hour it covers whatever the recipe runs, judged and counted by the issuer's grant and quotas for those weights. `mesh.md` said "that one model", which was wrong for a recipe, and is corrected.
- Why: pinning the weights would change the signed format, and an edit would refuse the rest of a running turn.
- Contradicts a requirement or design decision: no
- Status: accepted (user decision)

## DEV-19: The client's node checks a third node's recipe for a hosted session
- Ref: spec "A hosted session can run a recipe of a third node" (added)
- Implemented: the session host checked the recipe with its own access to the model node, so a host without access there refused the selection. The client's node now checks it and says so in the optional field `recipe_checked` of `querymt::session::SetSessionModel`; a host on a build without the field checks as before. The field grants nothing: the model node authorizes every request. `model_node_reports_access` asks the catalog when a grant does not name a recipe, since a grant names weights. `TurnEnv::require_turn_authority` used the session's model instead of `TurnPrincipal::host_binding`, which refused every turn on a pass or on the peer's own node below a grant for that model; this predates the change and affected plain models too.
- Kernel: `production_lines` 49738 to 49753, for the field and `ModelSelectionRequest::peer_recipe_checked`. `shortcut_applies` and `is_profile_model` of that request, only read together, are now `is_current_or_profile_model`.
- Contradicts a requirement or design decision: no
- Status: accepted (user decision for the field)
