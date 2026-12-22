# Design

## Context

See `proposal.md` for the motivation. This change builds on `add-model-recipes`, which has to be archived first; names below are the ones that change introduces.

What exists today:

- A node offers models to peers through `ProviderCatalogActor` (`crates/querymt-remote/src/provider_catalog.rs`, `ProviderCatalogEntry`: provider, model, label, family, quant). The guarded route (`provider_share/guarded.rs`, `GuardedProvider::catalog`) drops every entry the sender's grant does not allow, by `catalog_entry_allowed(grant, provider, model)`.
- The agent builds that catalog in `AgentProviderCatalogBackend::snapshot` (`crates/agent-mesh/src/provider_catalog_backend.rs`) from the model inventory's cached local snapshot. `snapshot` is synchronous and must not block.
- A chat request names `provider`, `model` and optional `params` (`ProviderChatRequest`, `provider_protocol.rs`). `GuardedProvider::build_request` limits `params` to `InferenceParams` and merges the host's defaults; `prepare` then calls `access(peer, provider, model)` (grant and quota) and `RemoteProviderBackend::prepare_chat` builds the provider (`AgentConfigProviderBackend` in `agent/remote/provider_host_backend.rs`).
- Kameo encodes these messages with `rmp_serde::to_vec_named` (maps), so an added optional field is read by an old node as an unknown key, and a missing one defaults.
- `enumerate_remote_models` (`crates/agent-mesh/src/model_enumerator.rs`) turns a peer's catalog into `ModelEntry` rows with `node_id` and `recipe: None`. `session/recipes.rs` fails a selection that names another node with `SelectError::LocalOnly`.

```mermaid
sequenceDiagram
    participant U as Picker on node A
    participant A as Agent A
    participant B as Agent B (holds the recipe)
    U->>A: list models
    A->>B: GetProviderCatalog
    B-->>A: entries, recipe entries filtered by A's grant
    A-->>U: rows under B's name
    U->>A: set model llama_cpp/recipe:r on node B
    A->>B: catalog of B (fresh, for this peer)
    A-->>U: refuse when not ready, else set the model
    U->>A: prompt
    A->>B: chat, model recipe:r, params from A
    B->>B: resolve recipe, check ready and support
    B->>B: grant and quota for the resolved model
    B-->>A: reply
```

## Goals / Non-Goals

**Goals:**
- The node that holds a recipe stays its only authority: state, fit, support and options are read there, each time.
- Nothing that was not already shared becomes reachable: a grant that does not cover the model a recipe resolves to does not cover the recipe.
- Old and new nodes keep working together.

**Non-Goals:**
- A new mesh message, a recipe document on the wire, or remote management of recipes (see the proposal's Non-goals).

## Decisions

### D1. The recipe travels as the model id, and the serving node resolves it

A session on another node sets its model to `recipe:<id>[@<variant>]` on the provider, and the request carries that string as `model`. The serving node resolves it in the backend, before the grant is checked. No field is added to the chat request.

*Alternatives.* (a) The client asks the peer for the resolved model and options once and sends them with every request: two steps, and the session keeps a snapshot that goes stale when the recipe is edited. (b) The client sends the recipe document: the peer would have to validate it again and could not trust its pin, and it breaks the rule that recipes are not shared between nodes. A model id is what the request already carries, and an old node refuses an id it does not know instead of running something else.

### D2. The catalog entry carries a summary, and is filtered by the resolved model

`ProviderCatalogEntry` gains `recipe: Option<PeerRecipe>` with `#[serde(default, skip_serializing_if = "Option::is_none")]`. For a recipe entry `model` is `recipe:<id>`, and `PeerRecipe` holds `title`, `status`, `provider_type`, `variants` (id and name), `ready`, `fit` and its reason, `support` and its reason, `resolves_to` (the model string) and `context_tokens` when the recipe sets a window. It holds no options, source or document.

`catalog_entry_allowed` is called with `resolves_to` for a recipe entry, so a Custom grant that lists specific models covers a recipe by its weights. `catalog_reply_allowed`, which re-checks a reply before it leaves, does the same.

*Alternative.* A separate `GetRecipeCatalog` message: another round trip, its own versioning, and the grant filter written twice. The existing catalog already answers "what may this peer see".

### D3. Resolution comes before access

`RemoteProviderBackend` gains `resolve_model(provider, model, params) -> Result<ResolvedModel, Error>`, whose default returns its input. `AgentConfigProviderBackend` overrides it: a model that is not `recipe:` is returned unchanged; a recipe is looked up in the node's `RecipeService`, checked (known, variant known, ready, provider runs and supports it, pin trusted) and replaced by its `model` and its options, with the request's `params` over them. `GuardedProvider::chat`, `contract` and the stream route call it first, then `build_request`, `authorize` and `access` with the resolved model. A model pass is verified for the model the sender named, as before.

*Host defaults and loading.* The serving node's profile options come under a request only for the profile's own provider and model, and never under a recipe, whose options are complete. A failed resolution carries the model the recipe runs now, and the grant is judged by it, so a sender that may not run the model is not told why the recipe does not resolve (DEV-16). `resolve_model` loads no provider: a configured one that is not loaded on the node is refused, as a pinned one is (DEV-14). A recipe entry admits its model only for a request that named the recipe (DEV-5).

Quotas, grants and the provider cache then see the same `provider/model/params` as a local session on that recipe would, so the node does not load the same weights twice.

*As built.* `querymt-agent-mesh` does not depend on `querymt-agent-providers`, so the backend reaches the recipe service through the kernel's `LocalModels` port, which gained the defaulted `resolve_peer_recipe` (and `local_recipe_offers_blocking` for D4) (DEV-2). Before anything is resolved, the guarded route refuses a sender whose grant does not reach the provider at all, and after a failed resolution one whose grant does not cover the model: the reason a name does not resolve is not told to such a sender (DEV-6, DEV-16). The direct access also requires the model to be in the node's catalog; a recipe entry admits the model it resolves to only while the recipe is ready, since a build of weights that are not on the node would download them, and a `recipe:` id is never itself an admitted model (DEV-5). The catalog is asked at admission only; afterwards the grant alone decides (DEV-16). The build gets the recipe's files as paths in the node's cache and fetches nothing (DEV-17).

*Alternative.* Resolve after `access`: the check would run on `recipe:r`, which no grant lists, or, worse, a rule that lets `recipe:` pass would run any model a recipe names. Resolving first removes that class of mistake.

### D4. The recipe summary is cached next to the model snapshot

`snapshot` stays synchronous. The inventory keeps a second cached list, built by the same refresh that builds the local snapshot, from `RecipeService::entries` (which already computes state, fit and support for the node). It is refreshed when a recipe is added or removed and when a download ends or is cancelled, through the `invalidate_local` call those paths already make. `AgentProviderCatalogBackend::snapshot` appends the recipe entries to the model entries.

*As built.* The offers are cached in the inventory's `LocalCatalog.recipe_offers`, computed by `RecipeService::offers` in the refresh that builds the local models. A recipe on a host-added provider is offered only while its pin is trusted and the build is already loaded on the node, and a peer's request for one whose build is not loaded fails with `provider_unavailable`: a peer's request never fetches or loads a provider artifact (DEV-4). Task 2.1 found no difference from `add-model-recipes`: recipe rows of the model list were already kept out of the catalog.

The first task pins today's behavior with a test: the node's own model entries are what the catalog lists, and no recipe entry reaches a peer. `add-model-recipes` states that recipes are local only, and this change is where that stops being true on purpose.

### D5. The client lists, checks and selects

`enumerate_remote_models` maps an entry with `recipe` to a `ModelEntry` with `recipe: Some(RecipeSummary)`, the peer's `node_id` and `node_label`, and the state and fit the peer sent. Rows are keyed by node as well as by id, so `llama_cpp/recipe:r` on this node and on a peer are two rows.

Selecting asks the one peer for a fresh catalog (the 10-second bound `enumerate_remote_models` uses), refuses with `recipe_not_downloaded`, `recipe_not_supported` or `recipe_unknown` naming the node when its entry says so, and otherwise sets the session's model and `provider_node_id`. The session's context limit is the window the peer's provider contract reports (DEV-7): the peer's contract route resolves the recipe and builds the provider with the recipe's options (its `n_ctx`), so the window the session gets is the one the recipe sets, as for a local recipe, whose window also comes from the provider's contract and not from the binding. The entry's `context_tokens` is for display only. The peer decides again on every request, so a recipe that changed in between fails there with the same error. `SelectError::LocalOnly` and `recipe_local_only` are removed.

*Alternative.* Trust the cached list when selecting: a recipe removed a minute ago would be set and then fail on the first prompt. One extra request at selection is cheap next to a model load.

### D6. Failures keep their names across the mesh

The serving node reports a recipe failure as a `RemoteProviderHostError` with a code (`recipe_unknown`, `recipe_variant_unknown`, `recipe_not_downloaded`, `recipe_not_supported`, `provider_not_trusted`) and the recipe's detail (variants, option, missing bytes). The requesting node maps these to the `AgentError::ModelSelectionRejected` data a local selection gives (DEV-8), and adds the node's name.

*As built.* No new `RemoteProviderHostError` variant, which a node that predates this change could not decode: the failure is an ordinary provider failure whose `code` is the recipe code and whose `error_type` carries the detail as JSON (`RemoteProviderHostError::recipe`, read back by `peer_recipe_failure`). `provider_unavailable` (DEV-4) travels the same way (DEV-3). A node that does not know `recipe:` models fails with "model not found" (a refusal of the name), which the requesting node shows as is. Selection-time rejections (D5) name the node by `node` and, when the peer's catalog has one, `node_label`; a failure on a prompt is mapped in the kernel (`provider_failure_from_execution_error`, from the session's `provider_node_id`) and names the node by `node` and in the message, without `node_label`, which the kernel has no lookup for; a client shows the label from the model list's entry of that node (DEV-11).

### D7. No remote management, and the picker shows it

A peer's row offers Enter and its variant buttons (when ready), and a list of its variants by name in place of details: no download, cancel, trust, options, link or TOML. A recipe that is not ready reads `Not downloaded on <node>` and Enter does nothing. The row follows the Design Guides: the state is in words, the node's name is shown the way other remote rows show it, and the disabled state is not color alone.

*Alternative.* Let the user start a download on the peer. It lets one node spend another's disk and bandwidth, and it needs its own consent model (who may do it, how much, how to cancel); that is a change of its own.

## Risks / Trade-offs

- **A recipe could widen a peer's access.** → D2 and D3 check the grant against the resolved model, in the catalog, the chat route and the quota; tests cover a Custom grant that lists the weights, one that does not, and one that lists only `recipe:` ids (which grants nothing).
- **The offered state is stale** (a download ended after the cache was built). → The cache is refreshed by the events that change it, selection asks again, and the serving node checks on every request.
- **Two copies of the same weights are loaded** (a local session on the recipe, and a peer's). → Both resolve through the same code to the same provider, model and params, so the provider cache holds one.
- **A peer's requests load a large model on the serving node.** → Not new: a peer with a grant can already request any model the grant covers. The entry shows the node's own fit assessment, but a recipe that does not fit is still offered (`ready = true` with `fit = "no"`).
- **An entry's `context_tokens` differs from what the recipe's options give on the node.** → The node derives it from the same options it applies; the requesting node only displays it; the session's window comes from the peer's provider contract (D5).
- **An old requesting node shows `recipe:r` as a plain model.** → Ignoring the new catalog key only keeps the catalog readable. Selecting the row needs an upgraded requesting agent: an old one takes every `recipe:` id for a recipe of its own and refuses one on another node.

## Migration Plan

No data migration. The wire field is optional and the encoding is by name, so nodes upgrade in any order and still read each other's catalogs. A node that has the change offers recipes at once; peers that do not know them ignore the key and list plain rows, which they cannot select until they are upgraded. Rolling back removes the entries and the `recipe:` model resolution; sessions already set to `recipe:` on a peer then fail on their next prompt with the peer's "model not found", and the user picks another model.
