## MODIFIED Requirements

### Requirement: Selecting a recipe that cannot be used
Selecting a recipe model id SHALL fail with an invalid-params error, leaving the session's model unchanged, when:
- no recipe has that id (the error names the id);
- the variant does not exist (the error lists the recipe's variants);
- the recipe's state is not `ready` (error data `error = "recipe_not_downloaded"`, `recipe`, and `missing_bytes` when known).

When the request names a mesh node other than this one, the node that holds the recipe SHALL decide, and the same failures SHALL be reported with the node named (see `peer-recipes`). No download SHALL start.

#### Scenario: Weights are missing
- **GIVEN** a recipe whose files are not cached
- **WHEN** a session's model is set to it
- **THEN** the request fails with `error = "recipe_not_downloaded"`, the session's model is unchanged, and no download starts

#### Scenario: Unknown recipe id
- **WHEN** a session's model is set to `llama_cpp/recipe:no-such`
- **THEN** the request fails with an error naming `no-such`

#### Scenario: Recipe on another node
- **WHEN** a session's model is set to a recipe id with `_meta.querymt.modelEntry.node_id` naming a peer that offers the recipe as ready
- **THEN** the session's model is set, and its requests run the recipe on that peer

#### Scenario: Recipe on another node that is not ready there
- **WHEN** a session's model is set to a recipe id naming a peer on which the recipe's files are missing
- **THEN** the request fails with `error = "recipe_not_downloaded"` naming the peer, and the session's model is unchanged
