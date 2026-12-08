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

## DEV-6: `Model` reads `recipe` and `default_recipe` on demand
- Ref: tasks.md 11.1 ("Parse `recipe` and `default_recipe` into `store::Model`")
- Planned: new fields on `store::Model`, filled by `parse_models`.
- Implemented: accessors `Model::recipe()` (a `RecipeInfo`) and `Model::default_recipe()` in `store/recipes.rs`, reading `Model::raw`; no new field.
- Why: `Model` is built by literal in many places (tests, fixtures, mesh code); a field would touch each of them for no gain, since `raw` already holds the agent's entry.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted. No spec names the storage; the picker reads the same data the agent sent. Design D12 and tasks.md 11.1 now describe the accessors.

## DEV-7: Cmd/Ctrl+Backspace and Cmd/Ctrl+I are handled by the picker, not by `keys.rs` actions
- Ref: tasks.md 11.2 ("Cmd/Ctrl+Backspace in `src/ui/keys.rs`"), design D12
- Planned: key bindings in `src/ui/keys.rs` for details and cancel.
- Implemented: the picker's search wrapper captures the search field's own `DeleteToBeginningOfLine` / `DeleteToPreviousWordStart` actions (what Cmd/Ctrl+Backspace is bound to in the field) and cancels the highlighted download when there is one, else lets the field edit as before; Cmd/Ctrl+I is a `capture_key_down` on the same wrapper. Nothing is added to `keys.rs`.
- Why: the field's `Input` context is deeper than any app binding, so a `keys.rs` binding of the same chord would lose, or (bound in the `Input` context) replace line deletion in every input. The quick panel's sheet gets the same handler and ignores Cmd/Ctrl+I (`details_allowed`).
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted. The spec's keys ("Cmd/Ctrl+Backspace SHALL cancel the download of the highlighted row", Cmd/Ctrl+I for details, none in the quick panel) hold; `cancel_with_the_keyboard` cancels with `cmd-backspace` through the real key path. Only where the handler lives differs from D12, which keeps the chords in the picker's context as decided. Design D12 and tasks.md 11.2 updated.

## DEV-8: A delegate's route starts a download but has no pending pick
- Ref: specs/model-picker "A downloaded recipe becomes the model that was asked for" (the session, new sessions in the mode, or the delegate)
- Planned: the downloaded recipe becomes the delegate's model too.
- Implemented: for `Target::Launch` without a mode (the delegate dialog) the download starts, but no pick is recorded; on completion the notification says the recipe is ready (not in use). Sessions and launch modes are covered.
- Why: the delegate route is applied by `QmtApp::route_delegate_model` from the dialog's state, which the store does not have; reaching it from the store needs an event back to the app.
- Contradicts a requirement or design decision: yes (the delegate case)
- Status: resolved
- Ruling: resolved in review. The store does have what it needs: `set_delegate_route(owner, delegate, change)` is the call `route_delegate_model` ends in. `Target::Launch` now carries `delegate: Option<(SessionKey, String)>` (set by `QmtApp::picker_target` while the delegate dialog picks), the picker records `PickTarget::Delegate { owner, delegate, base }` with `base` from the new `AgentsStore::delegate_route_key`, and on `completed` the store routes the delegate unless its route changed meanwhile. Test `recipe_downloads::download_completes_for_a_delegate` drives the dialog, Enter and the `completed` notification and checks `setDelegateModel` is sent with the recipe.

## DEV-9: Recipe search does not match the repository
- Ref: specs/model-picker "Recipes in search" (title, id, model file name and repository)
- Planned: the repository is searchable.
- Implemented: title, id, variant name and model file name are searched; the repository is not.
- Why: the `recipe` object of a model entry (specs/model-recipe-sessions "Recipe summary on a model entry") carries `model_file` but not the repository, so the picker does not have it without another request.
- Contradicts a requirement or design decision: yes (repository in search)
- Status: resolved
- Ruling: resolved in review. `RecipeSummary` gains `model_repo` (the repository of `model.ref`, omitted when empty); the session spec's field list does not exclude more fields. Desktop parses it into `RecipeInfo::model_repo` (the preview fills it from `recipe.model.repo`) and searches it next to the id. Tests: `list_tests::recipe_that_is_not_downloaded` asserts the field, `recipes::search_by_repository` finds a recipe by its repository only. Design D6 and the "Recipes in the agent" docs table name the field.

## DEV-10: Download sizes are binary units, rounded up
- Ref: specs/model-picker "Recipe rows" ("14.4 GB" for 15,408,000,000 bytes)
- Planned: 15,408,000,000 bytes read "14.4 GB".
- Implemented: `size_text` divides by 2^30 and rounds up to one decimal (14.35 → 14.4), dropping a trailing `.0`.
- Why: the spec's figure is only reproduced by binary units rounded up; decimal units would give 15.4 GB.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted. It reproduces the spec's only exact figure; the other sizes the specs quote ("15 GB", "4 GB") are round examples, not byte counts. In review, free space in "Needs … free; … available" is now rounded down (`free_size_text`), so it never reads as more than there is or as equal to a larger need. Design D12 states the rule.
