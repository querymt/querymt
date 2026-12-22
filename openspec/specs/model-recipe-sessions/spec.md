# model-recipe-sessions Specification

## Purpose

Defines how the agent offers model recipes to clients and applies them to sessions: recipes in the model list under each provider that runs them, the recipe extension methods, trusting and loading pinned provider builds, downloading weights with progress, what picking a recipe changes, and which sampling defaults local models get.

## Requirements

### Requirement: Recipes are listed as models
`querymt/models` SHALL list every valid saved or catalog recipe once under each provider that runs it, as an entry with `source = "recipe"`, `id` equal to the recipe's model id for that provider, `label` equal to its title, and a `recipe` object. Each variant SHALL be listed as its own entry with the variant's model id and `recipe.variant` set to `{ id, name }`. A recipe no provider runs SHALL NOT be listed.

#### Scenario: Recipe with one variant
- **GIVEN** a provider named `llama_cpp` and a recipe `qwen38-27b-iq4xs` with variant `instruct`
- **WHEN** a client calls `querymt/models`
- **THEN** the result has entries `llama_cpp/recipe:qwen38-27b-iq4xs` and `llama_cpp/recipe:qwen38-27b-iq4xs@instruct`, both with `source = "recipe"`

#### Scenario: llama.cpp provider not configured
- **GIVEN** no configured provider has a type with the base `llama_cpp`, and no recipe has a pin
- **WHEN** a client calls `querymt/models`
- **THEN** no entry has `source = "recipe"`

#### Scenario: Recipe under two providers
- **GIVEN** providers configured as `llama_cpp` and `fubar` whose plugins both report `llama_cpp`, and a recipe `qwen4-q4` for `llama_cpp`
- **WHEN** a client calls `querymt/models`
- **THEN** the result has the entries `llama_cpp/recipe:qwen4-q4` and `fubar/recipe:qwen4-q4`

#### Scenario: Build recipe listed only under its build
- **GIVEN** a provider `llama_cpp` reporting `llama_cpp`, a provider `fubar` reporting `llama_cpp+club3090`, and a recipe `qwen4-dspark` for `llama_cpp+club3090`
- **WHEN** a client calls `querymt/models`
- **THEN** the result has `fubar/recipe:qwen4-dspark` and no `llama_cpp/recipe:qwen4-dspark`

#### Scenario: Pinned recipe under a host-added provider
- **GIVEN** no configured provider reports `llama_cpp+club3090`, and a recipe `qwen4-dspark` for that type pinned to a digest starting `3f2a9c1e77b0`
- **WHEN** a client calls `querymt/models`
- **THEN** the result has the entry `llama_cpp+club3090-3f2a9c1e77b0/recipe:qwen4-dspark`

### Requirement: Provider facts on a recipe entry
The `recipe` object SHALL also have `provider_type` (the recipe's `provider.factory`), `support` (`supported`, `unsupported` or `unknown`) for the entry's provider, and `support_reason` when `support` is `unsupported`. On a host-added provider it SHALL have `pin` with `artifact`, `signer` (when the recipe names one) and `trusted` (boolean). A recipe whose support is `unsupported` SHALL still be listed.

#### Scenario: Recipe a build does not support
- **GIVEN** a recipe that sets an option the provider `fubar` does not accept
- **WHEN** a client calls `querymt/models`
- **THEN** the recipe's entry under `fubar` is listed with `recipe.support = "unsupported"` and a `recipe.support_reason` naming the option

#### Scenario: Pinned recipe not yet trusted
- **GIVEN** a recipe listed under a host-added provider whose artifact is not trusted
- **WHEN** a client calls `querymt/models`
- **THEN** its entry has `recipe.pin.artifact`, `recipe.pin.trusted = false` and `recipe.support = "unknown"`

#### Scenario: Recipe on a configured provider
- **GIVEN** a pinned recipe that a configured provider runs
- **WHEN** a client calls `querymt/models`
- **THEN** its entry has `recipe.provider_type` and no `recipe.pin`

### Requirement: Host-added providers list only recipes
A host-added provider SHALL list recipe entries only: no cached file and no other model SHALL be listed under it. Once a configured provider runs a recipe, the recipe SHALL be listed under that provider and no longer under a host-added one.

#### Scenario: No cached files under a host-added provider
- **GIVEN** a trusted host-added provider and cached GGUF files
- **WHEN** a client calls `querymt/models`
- **THEN** no entry with `source = "cached"` has that provider

#### Scenario: Build configured after a pin was trusted
- **GIVEN** a recipe listed under a trusted host-added provider
- **WHEN** the user configures a provider that reports the recipe's type and models are refreshed
- **THEN** the recipe is listed under the configured provider only

### Requirement: Recipe summary on a model entry
The `recipe` object of an entry SHALL have: `id`, `title`, `status`, `origin` (`saved` or `catalog:<name>`), `fit` (`yes`, `no` or `unknown`), `fit_reason` (when `fit` is `no`), `state` (`ready`, `missing` or `downloading`), `size_bytes` (when the recipe states it), `caveat_count`, and `model_file` (the file name of `model.ref`). A recipe whose fit is `no` SHALL still be listed.

#### Scenario: Recipe that is not downloaded
- **GIVEN** a catalog recipe from `querymt` with `model.size_bytes = 15408000000` whose files are not cached
- **WHEN** a client calls `querymt/models`
- **THEN** its entry has `recipe.state = "missing"`, `recipe.size_bytes = 15408000000` and `recipe.origin = "catalog:querymt"`

#### Scenario: Recipe that does not fit
- **GIVEN** a recipe that requires a 24 GB GPU on a machine with a 16 GB GPU
- **WHEN** a client calls `querymt/models`
- **THEN** its entry is listed with `recipe.fit = "no"` and a `recipe.fit_reason`

### Requirement: Cached files name their default recipe
A `querymt/models` entry for a cached GGUF file (`source = "cached"`) that a recipe covers under the entry's provider SHALL carry `default_recipe`: the model id, for that provider, of the file's default recipe among the covering recipes whose state is `ready`. An entry no ready recipe covers SHALL NOT carry it.

#### Scenario: Covered cached file
- **GIVEN** a cached file covered by the ready recipe `qwen4-q4`
- **WHEN** a client calls `querymt/models`
- **THEN** the file's entry has `default_recipe = "llama_cpp/recipe:qwen4-q4"`

#### Scenario: Covering recipe lacks its projector
- **GIVEN** a cached file whose only covering recipe also needs a projector that is not cached
- **WHEN** a client calls `querymt/models`
- **THEN** the file's entry has no `default_recipe`

### Requirement: Cached files say whether recipes apply
A `querymt/models` entry for a cached GGUF file SHALL carry `takes_recipes = true` when recipes are defined for the base of its provider's type, and SHALL NOT carry the key otherwise. An entry without it SHALL NOT carry `default_recipe`.

#### Scenario: Cached file under llama.cpp
- **GIVEN** a cached file listed under a provider reporting `llama_cpp`
- **WHEN** a client calls `querymt/models`
- **THEN** the file's entry has `takes_recipes = true`

#### Scenario: Cached file under another engine
- **GIVEN** the same cached file listed under a provider reporting `mistralrs`, and a ready recipe for `llama_cpp` that names the file
- **WHEN** a client calls `querymt/models`
- **THEN** that entry has no `takes_recipes` and no `default_recipe`

### Requirement: Picking a recipe sets the session's model and options
Selecting a recipe model id for a session, through `session/set_config_option` with `configId = "model"` or `session/set_model`, SHALL make the session run the recipe's model file with its effective options, including the projector, shards and draft model. Recipe options SHALL replace the same options of the provider's configuration. The session's reasoning effort and system prompt SHALL stay as they were.

#### Scenario: Session runs the recipe's options
- **GIVEN** a ready recipe with `n_ctx = 131072` and `kv_cache_type_k = "q8_0"`, and a provider configured with `n_ctx = 8192`
- **WHEN** a session's model is set to that recipe
- **THEN** the session's next request runs the recipe's model file with `n_ctx = 131072` and `kv_cache_type_k = "q8_0"`

#### Scenario: Provider options the recipe does not set are kept
- **GIVEN** the provider is configured with `n_threads = 8` and the recipe does not set threads
- **WHEN** a session's model is set to that recipe
- **THEN** the session's requests run with `n_threads = 8`

#### Scenario: Variant is applied
- **GIVEN** a ready recipe whose variant `instruct` sets `enable_thinking = false`
- **WHEN** a session's model is set to `llama_cpp/recipe:qwen38-27b-iq4xs@instruct`
- **THEN** the session's requests run with `enable_thinking = false`

#### Scenario: Reasoning effort is kept
- **GIVEN** a session with reasoning effort `high`
- **WHEN** its model is set to a recipe
- **THEN** its reasoning effort is still `high`

### Requirement: A session reports its recipe as its model
After a recipe is selected, the session's `model` config option SHALL have the recipe's model id as its current value, and `_meta.querymt.modelEntry.id` SHALL be that id, in the response, in later `config_option_update` notifications and when the session is loaded again.

#### Scenario: Model option after picking a recipe
- **WHEN** a session's model is set to `llama_cpp/recipe:qwen38-27b-iq4xs`
- **THEN** the response's `model` option has the current value `llama_cpp/recipe:qwen38-27b-iq4xs`

#### Scenario: Session loaded later
- **GIVEN** a session whose model was set to a recipe
- **WHEN** the session is loaded with `session/load`
- **THEN** its `model` option has the recipe's model id as its current value

### Requirement: Sessions keep the options they were given
A session SHALL keep running with the options it got when the recipe was selected, after the recipe is changed or removed. Selecting the recipe again SHALL apply its current content.

#### Scenario: Recipe removed while a session uses it
- **GIVEN** a session whose model is a saved recipe
- **WHEN** the recipe is removed and the session sends a prompt
- **THEN** the prompt runs with the model file and options the session was given

#### Scenario: Recipe changed and picked again
- **GIVEN** a session on a recipe with `n_ctx = 65536`, whose saved document is then changed to `n_ctx = 131072`
- **WHEN** the session's model is set to that recipe again
- **THEN** the session's next request runs with `n_ctx = 131072`

### Requirement: A session on a host-added provider
A session whose model is a recipe on a host-added provider SHALL run on that pinned artifact when it is loaded again, as long as the artifact is trusted, including after the recipe was removed or a provider of the same type was configured. When the trust was withdrawn, the session's next prompt SHALL fail with an error naming the artifact and SHALL NOT run on another provider.

#### Scenario: Session on a pinned build loaded later
- **GIVEN** a session whose model is a recipe on a trusted host-added provider
- **WHEN** the agent is restarted, the session is loaded and sends a prompt
- **THEN** the prompt runs on the pinned artifact with the options the session was given

#### Scenario: Trust withdrawn while a session uses the pin
- **GIVEN** a session whose model is a recipe on a host-added provider, whose trust entry was then removed
- **WHEN** the session is loaded and sends a prompt
- **THEN** the prompt fails with an error naming the artifact, and no other provider is used

### Requirement: Profiles that lock their providers get no host-added provider
In an agent whose profile locks its providers (provider mode `locked`), no recipe SHALL be listed under a host-added provider and no pinned artifact SHALL be loaded. A recipe that only a pinned artifact could run SHALL have no provider there.

#### Scenario: Profile with locked providers
- **GIVEN** an agent whose profile has the provider mode `locked`, and a trusted pinned artifact
- **WHEN** a client calls `querymt/models`
- **THEN** no entry is listed under a host-added provider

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

### Requirement: Selecting a recipe its provider cannot run
Selecting a recipe model id SHALL also fail with an invalid-params error, leaving the session's model unchanged, when:
- the provider named in the id does not run the recipe (the error names the recipe's type and the provider's type);
- the recipe or variant is `unsupported` on that provider (error data `error = "recipe_not_supported"`, `recipe` and `option`);
- the provider is host-added and its artifact is not trusted (error data `error = "provider_not_trusted"` and `artifact`).

#### Scenario: Recipe the build does not support is refused
- **GIVEN** a recipe that is `unsupported` on provider `fubar` because of the option `dspark_window`
- **WHEN** a session's model is set to `fubar/recipe:qwen4-dspark`
- **THEN** the request fails with `error = "recipe_not_supported"` and `option = "dspark_window"`, and the session's model is unchanged

#### Scenario: Untrusted pin is refused
- **GIVEN** a recipe listed under a host-added provider whose artifact is not trusted
- **WHEN** a session's model is set to it
- **THEN** the request fails with `error = "provider_not_trusted"` and the artifact, and nothing is fetched or loaded

#### Scenario: Provider of another type is refused
- **GIVEN** a provider `mrs` reporting `mistralrs` and a recipe `qwen4-q4` for `llama_cpp`
- **WHEN** a session's model is set to `mrs/recipe:qwen4-q4`
- **THEN** the request fails with an error naming `llama_cpp` and `mistralrs`

### Requirement: A covered cached file runs with its default recipe
Selecting a cached GGUF file's model id SHALL select the file's `default_recipe` when it has one: the session gets the recipe's options and reports the recipe as its model. A file without one SHALL run as before, with the provider's configuration only. The model named in the agent's own configuration SHALL keep that configuration's parameters and get no recipe.

#### Scenario: Cached file with a ready recipe
- **GIVEN** a cached file whose `default_recipe` is `llama_cpp/recipe:qwen4-q4`
- **WHEN** a session's model is set to the file's model id
- **THEN** the session's `model` option has the current value `llama_cpp/recipe:qwen4-q4` and its requests run with the recipe's options

#### Scenario: Cached file without a recipe
- **GIVEN** a cached file no recipe covers
- **WHEN** a session's model is set to the file's model id
- **THEN** the session's `model` option has the file's model id and no recipe options are applied

#### Scenario: Profile model keeps its parameters
- **GIVEN** the agent's configuration names a cached file as its model with `n_ctx = 32768`, and a recipe covers that file
- **WHEN** a session's model is set to that file's model id
- **THEN** its requests run with `n_ctx = 32768` and the session reports the file's model id

### Requirement: Local providers get no name-based sampling defaults
For a provider whose type has the base `llama_cpp` or `mistralrs`, whatever its configured name, the agent SHALL NOT add a temperature, top-p or top-k chosen from the model's name. For other providers the name-based defaults SHALL stay.

#### Scenario: Local Qwen model without a recipe
- **GIVEN** a `llama_cpp` model file named `Qwen4-35B-A3B-UD-Q4_K_XL.gguf` with no recipe and no configured temperature
- **WHEN** a session runs a request on it
- **THEN** the request's provider configuration has no `temperature` and no `top_p`

#### Scenario: Provider with another configured name
- **GIVEN** a provider configured as `local` whose plugin reports `llama_cpp`
- **WHEN** a session runs a request on a model whose name contains `qwen`
- **THEN** the request's provider configuration has no `temperature`

#### Scenario: Hosted Qwen model keeps its default
- **GIVEN** the hosted model `alibaba/qwen-2.5-coder` with no configured temperature
- **WHEN** a session runs a request on it
- **THEN** the request's provider configuration has `temperature = 0.55`

### Requirement: A patched build is treated as its base
A provider whose type is `<base>+<build>` SHALL be treated as a provider of `<base>` wherever the agent's behaviour depends on the provider type: cached GGUF files SHALL be listed for it as for its base, and it SHALL get no name-based sampling defaults when its base gets none.

#### Scenario: Cached files under a patched build
- **GIVEN** a provider `fubar` reporting `llama_cpp+club3090` and a cached GGUF file
- **WHEN** a client calls `querymt/models`
- **THEN** the file is listed under `fubar` with `source = "cached"` and `takes_recipes = true`

#### Scenario: Patched build gets no name-based defaults
- **GIVEN** a provider reporting `llama_cpp+club3090` and a model file whose name contains `qwen`, with no recipe and no configured temperature
- **WHEN** a session runs a request on it
- **THEN** the request's provider configuration has no `temperature` and no `top_p`

### Requirement: Previewing a recipe
`querymt/recipes/preview` with `reference` (string) SHALL resolve the reference and return the recipe without saving or downloading anything: `recipe` (its fields, with `sets`: the option names and values of `[config]`, and `sets` for each variant), `digest`, `origin`, `fit`, `fit_reason`, `state`, `saved` (whether a saved recipe has this id and digest) and `targets`. A reference that cannot be resolved, or an invalid recipe, SHALL give an error with the cause.

#### Scenario: Preview of a recipe URL
- **WHEN** a client calls `querymt/recipes/preview` with `reference = "https://example.com/qwen4.toml"`
- **THEN** the result has the recipe's title, model file, options, `origin = "example.com"`, a digest and `saved = false`, and no file is written or downloaded

#### Scenario: Preview of an invalid recipe
- **WHEN** the referenced document sets `config.system`
- **THEN** the call fails with an error naming `config.system`

#### Scenario: Preview without the provider
- **GIVEN** no configured provider has a type with the base `llama_cpp`
- **WHEN** a client previews a valid recipe for `llama_cpp` without a pin
- **THEN** the result has empty `targets` and a `problem` saying no provider of type `llama_cpp` is set up

### Requirement: Recipe targets
The `targets` of a previewed, read or added recipe SHALL be an array with one entry per provider that runs the recipe: `provider` (its name), `model_id`, `support`, `support_reason` (when unsupported) and, for a host-added provider, `pin` as on a model entry. A recipe no provider runs SHALL have empty `targets` and a `problem` naming its provider type.

#### Scenario: Targets of a recipe two providers run
- **GIVEN** providers `llama_cpp` and `fubar` both run the previewed recipe `qwen4-q4`
- **WHEN** a client calls `querymt/recipes/preview`
- **THEN** `targets` has two entries, with the model ids `llama_cpp/recipe:qwen4-q4` and `fubar/recipe:qwen4-q4`

#### Scenario: Targets of a pinned recipe
- **GIVEN** no configured provider runs the previewed recipe, which has a pin
- **WHEN** a client calls `querymt/recipes/preview`
- **THEN** `targets` has one entry, for the host-added provider, with `pin.artifact` and `pin.trusted`

### Requirement: Adding a recipe
`querymt/recipes/add` with `reference`, `digest` and optional `replace` (boolean, default `false`) SHALL save the referenced recipe and return its `targets`. It SHALL fail with `error = "recipe_changed"` when the resolved document's digest differs from `digest`, and with `error = "recipe_exists"` when a different recipe is saved under the id and `replace` is false. After a recipe is added, `querymt/models/changed` SHALL be sent.

#### Scenario: Add after preview
- **GIVEN** a client previewed a URL and got digest `ab12…`
- **WHEN** it calls `querymt/recipes/add` with that URL and digest
- **THEN** the recipe is saved, its `targets` are returned, and `querymt/models/changed` is sent

#### Scenario: Document changed since the preview
- **GIVEN** the document at the URL changed after the preview
- **WHEN** the client calls `querymt/recipes/add` with the old digest
- **THEN** the call fails with `error = "recipe_changed"` and nothing is saved

#### Scenario: Id already saved
- **GIVEN** a different recipe is saved under the same id
- **WHEN** the client calls `querymt/recipes/add` without `replace`
- **THEN** the call fails with `error = "recipe_exists"` and the saved recipe is unchanged

### Requirement: Reading and removing a recipe
`querymt/recipes/get` with `id` SHALL return what a preview returns, plus `toml` (the recipe document) and `link` (its `qmt://recipe/` link). `querymt/recipes/remove` with `id` SHALL delete the saved recipe and send `querymt/models/changed`; it SHALL fail with `error = "recipe_not_saved"` for an id that is not saved, including a catalog recipe. Removing a recipe SHALL NOT delete downloaded files.

#### Scenario: Link of a saved recipe
- **WHEN** a client calls `querymt/recipes/get` for a saved recipe
- **THEN** the result's `link` resolves to a document equal to the result's `toml`

#### Scenario: Remove a saved recipe
- **WHEN** a client calls `querymt/recipes/remove` for a saved recipe
- **THEN** the recipe is no longer listed by `querymt/models`, its model files stay in the cache, and `querymt/models/changed` is sent

#### Scenario: Remove a catalog recipe
- **WHEN** a client calls `querymt/recipes/remove` for an id that only a catalog has
- **THEN** the call fails with `error = "recipe_not_saved"`

### Requirement: Trusting a pinned artifact from a client
`querymt/recipes/trustProvider` with `artifact` (string) and `confirm` (boolean, default `false`) SHALL check the artifact's signature and record its trust when the signature verifies for QueryMT's trusted signer, or when `confirm` is `true`. It SHALL then return `trust` (`host-signer`, `signer` or `digest`) and send `querymt/models/changed`.

#### Scenario: Trust without confirmation
- **GIVEN** a pinned artifact whose signature verifies for QueryMT's trusted signer
- **WHEN** a client calls `querymt/recipes/trustProvider` with the artifact
- **THEN** the call returns `trust = "host-signer"`, the artifact is recorded as trusted, and `querymt/models/changed` is sent

#### Scenario: Trust after confirmation
- **GIVEN** a pinned artifact without a signature that verifies
- **WHEN** a client calls `querymt/recipes/trustProvider` with `confirm = true`
- **THEN** the call returns `trust = "digest"` and the artifact is recorded as trusted

### Requirement: Trust that needs confirmation is refused first
Without `confirm`, `querymt/recipes/trustProvider` for an artifact whose signature does not verify for QueryMT's trusted signer SHALL record nothing and fail with `error = "provider_confirmation_required"`, `artifact`, `signature` (`verified`, `not_verified` or `unchecked`) and, when verified, `signed_by`.

#### Scenario: Confirmation required
- **GIVEN** a pinned artifact whose signature verifies only for the signer its recipe names
- **WHEN** a client calls `querymt/recipes/trustProvider` without `confirm`
- **THEN** the call fails with `error = "provider_confirmation_required"`, `signature = "verified"` and `signed_by` naming that signer, and nothing is recorded

### Requirement: Only artifacts a recipe pins can be trusted
`querymt/recipes/trustProvider` SHALL fail with `error = "unknown_artifact"`, recording nothing, when no saved or catalog recipe pins `artifact`.

#### Scenario: Artifact no recipe pins
- **WHEN** a client calls `querymt/recipes/trustProvider` with an artifact that no saved or catalog recipe pins
- **THEN** the call fails with `error = "unknown_artifact"` and nothing is recorded

### Requirement: Downloading a recipe's files
`querymt/recipes/download` with `id` SHALL start downloading the recipe's missing files from Hugging Face, at `model.revision` when set, and return at once with `state`. Calling it for a recipe that is downloading or ready SHALL return that state and start nothing. While one recipe downloads, a call for another SHALL fail with `error = "download_in_progress"` naming the running recipe.

#### Scenario: Start a download
- **GIVEN** a recipe whose files are not cached
- **WHEN** a client calls `querymt/recipes/download`
- **THEN** the call returns `state = "downloading"` without waiting for the files

#### Scenario: Download of a ready recipe
- **WHEN** a client calls `querymt/recipes/download` for a recipe whose state is `ready`
- **THEN** the call returns `state = "ready"` and no request is sent to Hugging Face

#### Scenario: Second recipe while one downloads
- **GIVEN** recipe `a` is downloading
- **WHEN** a client calls `querymt/recipes/download` for recipe `b`
- **THEN** the call fails with `error = "download_in_progress"` and `recipe = "a"`

### Requirement: Downloading for a host-added provider
For a recipe that runs on a host-added provider, `querymt/recipes/download` SHALL fetch the pinned artifact before the recipe's files, and SHALL fail with `error = "provider_not_trusted"` and `artifact`, starting nothing, when the artifact is not trusted. While the artifact is fetched, `downloadProgress` SHALL carry `phase = "provider"`. When the fetched artifact reports another type than the recipe's, the download SHALL end as `failed` with an error naming both types.

#### Scenario: Download fetches the pinned artifact first
- **GIVEN** a recipe on a trusted host-added provider, with neither the artifact nor the files fetched
- **WHEN** a client calls `querymt/recipes/download`
- **THEN** clients receive `downloadProgress` with `phase = "provider"`, then progress for the files, and after `completed` the entry has `recipe.state = "ready"` and a known `recipe.support`

#### Scenario: Download for an untrusted pin
- **GIVEN** a recipe on a host-added provider whose artifact is not trusted
- **WHEN** a client calls `querymt/recipes/download`
- **THEN** the call fails with `error = "provider_not_trusted"` and nothing is fetched

#### Scenario: Fetched artifact reports another type
- **GIVEN** a recipe for `llama_cpp+club3090` whose trusted pinned artifact reports `llama_cpp`
- **WHEN** its download runs
- **THEN** a `downloadProgress` with `state = "failed"` names both types, and the recipe's files are not downloaded

### Requirement: Not enough disk space
When a recipe states `model.size_bytes` and the volume of the Hugging Face cache has less free space than the bytes still missing, `querymt/recipes/download` SHALL fail with `error = "not_enough_disk_space"`, `needed_bytes` and `free_bytes`, and start nothing.

#### Scenario: Volume too full
- **GIVEN** a recipe of 15 GB, none of it cached, and 4 GB of free space
- **WHEN** a client calls `querymt/recipes/download`
- **THEN** the call fails with `error = "not_enough_disk_space"`, `needed_bytes` of 15 GB and `free_bytes` of 4 GB

### Requirement: Download progress
While a recipe downloads, the agent SHALL send `querymt/recipes/downloadProgress` to every client with `id`, `state` (`downloading`, `completed`, `failed` or `cancelled`), `bytes_done`, and when known `bytes_total` and `bytes_per_second`; a failure carries `error`. Bytes SHALL be totals over all the recipe's files. At most 4 notifications per second SHALL be sent per recipe, and the final state SHALL always be sent.

#### Scenario: Progress during a download
- **WHEN** a recipe with two files downloads
- **THEN** clients receive `downloadProgress` notifications whose `bytes_done` grows and whose `bytes_total` is the sum of both files

#### Scenario: Download completes
- **WHEN** the last file of a recipe has been downloaded
- **THEN** a `downloadProgress` with `state = "completed"` is sent, then `querymt/models/changed`, and the recipe's entry has `recipe.state = "ready"`

#### Scenario: Download fails
- **WHEN** Hugging Face answers that a file does not exist
- **THEN** a `downloadProgress` with `state = "failed"` and an `error` naming the file is sent, and the recipe's state is `missing`

### Requirement: Download state in the model list
While a recipe downloads, its `querymt/models` entry SHALL have `recipe.state = "downloading"` and `recipe.download` with `bytes_done` and, when known, `bytes_total`, so a client that connects later sees it.

#### Scenario: Client connects during a download
- **GIVEN** a recipe is downloading
- **WHEN** a newly connected client calls `querymt/models`
- **THEN** the recipe's entry has `recipe.state = "downloading"` and `recipe.download.bytes_done`

### Requirement: Cancelling a download
`querymt/recipes/cancelDownload` with `id` SHALL stop the recipe's download, send a `downloadProgress` with `state = "cancelled"`, and return the recipe to `missing`. For a recipe that is not downloading it SHALL succeed and do nothing. After a cancel, a download of any recipe SHALL be accepted again.

#### Scenario: Cancel a running download
- **GIVEN** a recipe is downloading
- **WHEN** a client calls `querymt/recipes/cancelDownload`
- **THEN** no more bytes are fetched, a `downloadProgress` with `state = "cancelled"` is sent, and the entry's `recipe.state` is `missing`

#### Scenario: Cancel when nothing downloads
- **WHEN** a client calls `querymt/recipes/cancelDownload` for a recipe that is not downloading
- **THEN** the call succeeds and no notification is sent

### Requirement: Recipe methods are advertised
`querymt/capabilities` SHALL list `querymt/recipes/preview`, `querymt/recipes/add`, `querymt/recipes/remove`, `querymt/recipes/get`, `querymt/recipes/trustProvider`, `querymt/recipes/download` and `querymt/recipes/cancelDownload` in `methods`, and `querymt/recipes/downloadProgress` in `notifications`.

#### Scenario: Capabilities list the recipe methods
- **WHEN** a client calls `querymt/capabilities`
- **THEN** `methods` contains the seven `querymt/recipes/…` methods and `notifications` contains `querymt/recipes/downloadProgress`

### Requirement: The agent keeps recipes current
`querymt/refreshModels` SHALL read the saved recipes again and refresh stale catalogs. Listing models SHALL NOT wait for a catalog fetch: it uses the local copies, and a `querymt/models/changed` SHALL be sent when a fetched catalog changes the list.

#### Scenario: Recipe file added by hand
- **GIVEN** a valid recipe file is copied into the saved recipes folder
- **WHEN** a client calls `querymt/refreshModels` and then `querymt/models`
- **THEN** the recipe is listed

#### Scenario: Catalog fetched in the background
- **GIVEN** a stale catalog whose new version has one more recipe
- **WHEN** a client calls `querymt/models`
- **THEN** the call answers from the local copy, and after the fetch a `querymt/models/changed` is sent and the new recipe is listed
