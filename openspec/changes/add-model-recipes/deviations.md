# Deviations

## DEV-1: `qmt-llama-cpp` depends on `querymt-recipes` as a dev-dependency
- Ref: tasks.md 1.3 and 2.4
- Planned: 1.3 requires that `cargo tree -i querymt-recipes --workspace --depth 1` lists no `qmt-*` package; 2.4 requires a dev-dependency of `qmt-llama-cpp` on `querymt-recipes`.
- Implemented: the dev-dependency of 2.4 exists, so the unrestricted command lists `qmt-llama-cpp`. With `-e normal,build` (what ships and what the wasm plugin builds link) no `qmt-*` package and not `querymt-gpui` is listed.
- Why: the two tasks cannot both hold literally; the dev-dependency is only used by one test and is never linked into the plugin.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted. D2 itself requires the test in `qmt-llama-cpp`, so the dev-dependency is planned; D1's purpose (plugin and wasm builds unaffected) holds, `-e normal,build` lists only `querymt-agent-runtime`. tasks.md 1.3 now uses `-e normal,build` and permits dev-dependencies; design D1 names the exception.

## DEV-2: `download_hf_files` takes a total hint
- Ref: tasks.md 4.1, design D7
- Planned: `download_hf_files(files, revision, progress)`.
- Implemented: `download_hf_files(files, revision, total_hint, progress)`, plus a generic `download_files_with` that takes the per-file download as a closure (used by the unit test). `total_hint` (for example the recipe's `model.size_bytes`) is the reported total until every file has reported its own size, so the percentage does not jump when the next file starts.
- Why: files that have not started have no known size; without a hint the aggregated total is unknown for most of a multi-file download.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted. An extra optional argument; it serves the spec's "Bytes SHALL be totals over all the recipe's files". Design D7 and tasks.md 4.1 updated to the signature.

## DEV-3: Session selection tests assert stored parameters, and the merge through `resolve_provider_config`
- Ref: tasks.md 7.1 (`llama.cpp provider not configured`) and 7.3 (tests use a recording factory and assert the configuration it receives)
- Planned: 7.3 tests assert the configuration a recording `llama_cpp` factory receives; 7.1 lists through `enumerate_local_catalog` for the not-configured case.
- Implemented: the recording `llama_cpp` factory exists (`session::recipes::select_tests::Recording`) and `Fx::received()` reads what it receives, but the select tests assert the parameters stored in the session's LLM configuration (what the provider is built from), and `provider_options_the_recipe_does_not_set_are_kept` asserts the merge of provider static configuration and session parameters through `resolve_provider_config` (only with the `oauth` feature, where `builder_config` is exposed). `llama_cpp_provider_not_configured` checks `llama_provider_name(&[]) == None`, the function `enumerate_local_catalog` uses to decide whether to list recipes.
- Why: provider static configuration cannot be injected into a statically registered test factory; the stored parameters plus the production merge cover the same behaviour.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: mostly resolved in review, the rest accepted. The recording factory's schema now keeps the inspected keys, so `session_runs_the_recipes_options` and `variant_is_applied` also assert what the factory receives (`Fx::received`); `provider_options_the_recipe_does_not_set_are_kept` asserts the merged `pruned_config_str` without the `oauth` gate; `llama_cpp_provider_not_configured` now lists through `enumerate_local_catalog` with a saved recipe and no `llama_cpp` provider. What stays: the static `n_threads` is checked through `resolve_provider_config` with an explicit binding, since a statically registered factory has no static configuration; tasks.md 7.3 says so.

## DEV-4: Recipe service is held in an `ArcSwapOption` on `SessionProvider`
- Ref: design D4 ("injected into `SessionProvider`")
- Planned: a resolver owned by `SessionProvider`.
- Implemented: `SessionProvider::recipes: Arc<ArcSwapOption<RecipeService>>`, set by `AgentConfigBuilder::new` from the environment (`RecipeService::from_environment`) and replaceable by tests (`set_recipes`). Agents built without the builder have no recipes.
- Why: clones of the provider share it, and tests must replace the one the builder installs.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted. It is still injected into `SessionProvider` and reached through `self.config.provider`, as D4 decides; only the holder type differs. Design D4 updated.

## DEV-5: Recipe entries of variants are labelled `<title> (<variant name>)`
- Ref: specs/model-recipe-sessions "Recipes are listed as models"
- Planned: `label` equal to the recipe's title; no rule for variant entries.
- Implemented: the entry of a variant has the label `<title> (<variant name>)`; the recipe's own entry has the title.
- Why: two entries with the same label would be indistinguishable in a client.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted. The requirement's `label` rule is met by the recipe's own entry; for variant entries the spec fixes only the id and `recipe.variant`. The model-picker spec composes a variant row from the title and the variant name, which Desktop reads from `recipe`, not from `label`. Design D5 documents the label.
