# peer-recipes Specification

## Purpose

Defines how a mesh node offers the model recipes it can run to its peers, runs one for a peer under that peer's grant, and how a client shows and picks a peer's recipe, without moving a recipe document or starting a download on another node.

## Requirements

### Requirement: A node offers its recipes to peers
A node SHALL list in the provider catalog it offers to peers one entry for each recipe it can run, under each provider that runs it. Each entry SHALL carry the recipe's id, title, status, variants, the provider's type, whether its files are ready, whether it fits the node, whether the provider supports it (with the reason when not), the model the recipe resolves to, and the context window it sets when it sets one. It SHALL NOT carry the recipe document, its options or its source.

#### Scenario: Recipe on a configured provider
- **GIVEN** a node with provider `llama_cpp` and a saved recipe `qwen4-q4` for `llama_cpp` with two variants
- **WHEN** a peer with a grant that covers the recipe's model asks for the node's catalog
- **THEN** the catalog has an entry `llama_cpp/recipe:qwen4-q4` with the recipe's title, status and two variants, and no options

#### Scenario: Recipe under two providers
- **GIVEN** two providers of the node run the same recipe
- **WHEN** a peer asks for the node's catalog
- **THEN** the recipe has one entry per provider

#### Scenario: Recipe for a build the node does not have
- **GIVEN** a recipe for `llama_cpp+club3090` and no provider of that type
- **WHEN** a peer asks for the node's catalog
- **THEN** the recipe has no entry

### Requirement: Recipe state and fit are those of the offering node
An entry SHALL say `ready` only when the files of the recipe are in the offering node's cache, and its fit SHALL be computed for the offering node's machine. A client SHALL NOT compute either for a peer's recipe.

#### Scenario: Weights present on the peer only
- **GIVEN** a recipe whose files are cached on node B and not on node A
- **WHEN** node A lists the models of node B
- **THEN** the recipe's entry says `ready`

#### Scenario: Recipe that does not fit the peer
- **GIVEN** a recipe that needs 48 GB of GPU memory and a peer with 24 GB
- **WHEN** a node lists the peer's models
- **THEN** the entry says it does not fit, with the peer's reason

### Requirement: Recipe entries follow the peer's grant
A recipe entry SHALL be offered to a peer, and a request for it SHALL be served, only when the peer's grant covers the provider and the model the recipe resolves to. A grant that lists specific models SHALL cover a recipe by the model it resolves to, not by the recipe's id. A host-added provider's recipe SHALL be offered only while the offering node trusts the pinned artifact.

#### Scenario: Custom grant that lists the model
- **GIVEN** a peer whose Custom grant lists the model `hf:o/r:m.gguf` and a recipe that resolves to it
- **WHEN** the peer asks for the node's catalog
- **THEN** the recipe's entry is in the answer

#### Scenario: Custom grant that does not list the model
- **GIVEN** a peer whose Custom grant does not list the model a recipe resolves to
- **WHEN** the peer asks for the node's catalog, or requests a chat with that recipe
- **THEN** the entry is not in the answer, and the request is refused with an access error

#### Scenario: Pinned artifact that is not trusted
- **GIVEN** a recipe on a host-added provider whose artifact the node does not trust
- **WHEN** a peer with Full access asks for the node's catalog
- **THEN** the recipe has no entry, and nothing is fetched or loaded

### Requirement: A peer's recipe is resolved on the serving node
A chat request for the model `recipe:<id>` or `recipe:<id>@<variant>` SHALL be resolved by the serving node: it SHALL load its own recipe, check that the files are ready and that the provider runs and supports it, and run the model the recipe names with the recipe's options. Options the request carries SHALL win over the recipe's. The requesting node SHALL NOT send recipe options or a recipe document.

#### Scenario: Chat with a peer's recipe
- **GIVEN** a ready recipe on node B that sets `n_ctx = 65536` and `temperature = 0.6`
- **WHEN** node A requests a chat on B with the model `recipe:r` and `temperature = 0.2`
- **THEN** B runs the recipe's model with `n_ctx = 65536` and `temperature = 0.2`

#### Scenario: Variant on the peer
- **WHEN** node A requests a chat on B with the model `recipe:r@instruct`
- **THEN** B runs the recipe with that variant's options applied

#### Scenario: Recipe edited on the peer
- **GIVEN** a session on node A running a recipe of node B
- **WHEN** the recipe is replaced on B and the session's next request arrives
- **THEN** B runs the replaced recipe

### Requirement: A peer's recipe runs under the peer's grant and quota
A request for a recipe SHALL be decided by the sender's grant for the model the recipe resolves to, and counted against that model's quotas, as a request for the model by name is.

#### Scenario: Quota of the resolved model
- **GIVEN** a grant with a request quota for model `hf:o/r:m.gguf`
- **WHEN** the peer chats with a recipe that resolves to that model
- **THEN** the request is counted against that quota

#### Scenario: Provider outside the grant
- **GIVEN** a grant that does not list the provider the recipe runs on
- **WHEN** the peer requests a chat with the recipe
- **THEN** the request is refused with an access error and nothing is loaded

#### Scenario: Recipe retargeted to a model outside the grant
- **GIVEN** a grant that covers the model a recipe ran before it was edited, and not the one it runs now, whose files are missing
- **WHEN** the peer requests a chat with the recipe
- **THEN** the request is refused with an access error that does not say why the recipe does not resolve

#### Scenario: Model no longer shared while a request runs
- **WHEN** a model leaves the node's catalog while a peer's request for it runs
- **THEN** the request completes, and a new request for the model is refused

### Requirement: A peer's recipe that cannot be used fails with a reason
Selecting a peer's recipe for a session, and a chat request for one, SHALL fail with the error a local selection would give: `recipe_unknown`, `recipe_variant_unknown` (listing the variants), `recipe_not_downloaded`, `recipe_not_supported` (naming the option) or `provider_not_trusted`. The error SHALL name the node. The session's model SHALL stay unchanged and no download SHALL start.

#### Scenario: Weights missing on the peer
- **GIVEN** a recipe whose files are not cached on node B
- **WHEN** a session on node A is set to that recipe on B
- **THEN** the request fails with `error = "recipe_not_downloaded"` naming B, and the session's model is unchanged

#### Scenario: Recipe removed on the peer after it was listed
- **WHEN** a session is set to a recipe that node B no longer has
- **THEN** the request fails with `error = "recipe_unknown"` naming B

### Requirement: A hosted session can run a recipe of a third node
When a client selects a recipe of a third node (neither the session host nor the client's own node) for a session on another host, the client's node SHALL check the recipe with its own access to that node, and the host SHALL NOT need access there. When the client's node does not see the recipe, the host SHALL check it with its own access.

#### Scenario: Host without access to the third node
- **GIVEN** a client with session access on host H, a Custom grant on node M that lists the weights of recipe `r`, and no grant for H on M
- **WHEN** the client selects `r` on M for a session on H and prompts
- **THEN** the turn runs on M and is counted against the client's quota there

### Requirement: A model pass can name a recipe
A client whose grant on a third node covers a recipe's weights SHALL get a model pass for the recipe. The pass SHALL cover the model the recipe runs when a request arrives, within the grant and quotas of its issuer.

#### Scenario: Recipe retargeted while a pass is valid
- **GIVEN** a valid pass for `recipe:r`, and `r` edited to run other weights
- **WHEN** a request with the pass arrives
- **THEN** it runs the new weights, counted against their quota, if the issuer's grant covers them, and is refused with `mesh_access_denied` otherwise

### Requirement: Nothing is downloaded or changed on a peer
A request from another node SHALL NOT download files, save, replace, trust or remove a recipe, fetch or load a provider artifact, or cancel a download on the serving node. Those actions SHALL be possible only to the node's own user.

#### Scenario: Selecting a recipe that is not ready
- **WHEN** a client selects a peer's recipe whose files are missing
- **THEN** no download starts on the peer

#### Scenario: File removed after the recipe was checked
- **GIVEN** a peer's request for a ready recipe that the node has resolved
- **WHEN** a file of the recipe is gone before the provider opens it
- **THEN** the request fails with `error = "recipe_not_downloaded"`, and nothing is downloaded

#### Scenario: Recipe without a projector
- **GIVEN** a ready recipe that names no projector and does not set `text_only`
- **WHEN** a peer requests a chat with it
- **THEN** it runs with a projector cached beside the model, or as text only, and nothing is asked from the repository

#### Scenario: Recipe management from another node
- **WHEN** a peer asks the node to add, remove, download or trust a recipe
- **THEN** the node has no such request for peers and changes nothing

### Requirement: A client shows a peer's recipes
A client's model list SHALL show a peer's recipe entries under the peer's name, with the recipe's title, status, variants, state and fit as the peer sent them. A recipe that is not ready on the peer SHALL be shown with that state and SHALL NOT be selectable. Actions that change the peer (download, cancel, trust, add, remove) SHALL NOT be offered for it, and it SHALL NOT offer to copy a link or a document.

#### Scenario: Peer's recipe that is ready
- **GIVEN** a peer `workstation` with a ready recipe `qwen4-q4`
- **WHEN** the user opens the model picker
- **THEN** a row for `qwen4-q4` names `workstation`, says it is ready, and can be picked

#### Scenario: Variant of a peer's recipe
- **GIVEN** a peer's ready recipe with variant `fast`
- **WHEN** the user picks `fast` on the recipe's row, or in the list of its variants
- **THEN** the session's model becomes `recipe:<id>@fast` on that node

#### Scenario: Peer's recipe that is not ready
- **GIVEN** a peer's recipe whose files are missing there
- **WHEN** the user opens the model picker and shows the recipes that are not on the peer's disk
- **THEN** its row says `Not downloaded on workstation`, offers no download, and Enter does nothing

#### Scenario: Same recipe on two nodes
- **GIVEN** a recipe with the same id on this node and on a peer
- **WHEN** the user opens the model picker
- **THEN** both rows are listed, each naming its node, and picking one never runs the other

### Requirement: Peers without recipe support still interoperate
A node that predates recipe entries SHALL be unaffected by their presence in a catalog it did not ask for, and a node that receives a catalog without recipe entries SHALL list the peer's models as before. A request for `recipe:<id>` to a node that does not resolve recipes SHALL fail with an error that names the model, and SHALL NOT run another model.

#### Scenario: Catalog from an older peer
- **WHEN** a node lists the models of a peer that sends no recipe entries
- **THEN** the peer's models are listed and no recipe row appears for it

#### Scenario: Request to an older peer
- **WHEN** a request for `recipe:r` reaches a peer that does not resolve recipes
- **THEN** the request fails naming the model, and no other model is run
