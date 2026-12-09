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

## DEV-CLI-1: The llama.cpp provider is found from `providers.toml` without loading plugins
- Ref: design D11 ("the first configured provider whose factory is `llama_cpp`"), specs/model-recipe-cli "Running with a recipe"
- Planned: the provider that runs `llama_cpp` is found through the plugin registry, as the agent does.
- Implemented: `recipes::plan::llama_provider` reads the configured providers (`name`, and the optional `factory` key) without loading a plugin: the provider named `llama_cpp`, else the first (by name) whose `factory = "llama_cpp"`. A provider with another name and no `factory` key is not recognised, and `qmt -r` then says the llama.cpp provider is not set up.
- Why: the registry loads plugins lazily; loading every plugin (OCI pulls, WASM compile) just to start a run is slow, and the factory name is not known without loading.
- Contradicts a requirement or design decision: no
- Status: resolved
- Ruling: resolved in review. D11 decides the factory, not the name; reading only `providers.toml` missed a provider such as `name = "local"` with the llama.cpp plugin and no `factory` key, which the spec counts as a configured provider that runs `llama_cpp`. `main.rs::plan_recipe` now also takes the factory of every already loaded binding (`list_bindings`), loads the provider an explicit-model run uses anyway (so matching works for it), and, only when no llama.cpp provider is found that way, loads the providers whose factory is unknown through `PluginRegistry::get` (`learn_factories`) before reporting it is not set up. A normal run loads no extra plugin. Design D11 describes this.

## DEV-CLI-2: Lint fixes in code outside the recipes work
- Ref: tasks.md 9.7 (`cargo clippy -p querymt-cli --all-targets -- -D warnings`)
- Planned: the check passes with the new code only.
- Implemented: the check already failed before this change (rustc/clippy 1.100): `visualize_tool_call` unused (`utils.rs`), `&Box<dyn LLMProvider>` parameters (`chat.rs`, `embed.rs`), `large_enum_variant` on `StreamOrResponse` and `items_after_test_module` in `chat.rs`. Fixed mechanically: `#[allow(dead_code)]`, `#[allow(clippy::large_enum_variant)]`, `#[allow(clippy::items_after_test_module)]`, parameters changed to `&dyn LLMProvider` (callers pass `&*provider`). No behaviour change.
- Why: 9.7 cannot pass otherwise.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted. Mechanical lint fixes (`#[allow]`, `&Box<dyn LLMProvider>` to `&dyn LLMProvider`) with no behaviour change; checked the diff of `chat.rs`, `embed.rs`, `utils.rs`. tasks.md 9.7 notes it.

## DEV-CLI-3: `--yes` is a global flag; `--recipe` conflicts with `--no-recipe`
- Ref: tasks.md 9.1, specs/model-recipe-cli "One question before saving or downloading"
- Planned: `--yes/-y` on `CliArgs`; nothing about `--no-recipe` together with `--recipe`.
- Implemented: `--yes` is `global = true`, so `qmt recipes add <ref> -y` and `qmt -r <ref> -y` both work. `--recipe` together with `--no-recipe` fails with an error naming both (contradictory flags).
- Why: the spec uses `qmt recipes pull <id> -y`; a global flag is the least code. The conflict error avoids a silent choice.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted. `--yes` stays on `CliArgs` as D11 says; `global = true` is what lets the spec's `qmt recipes pull <id> -y` parse. Refusing `--recipe` with `--no-recipe` contradicts no requirement. Design D11 updated.

## DEV-CLI-4: Tests of the interrupted download and the declined question assert the step outcome
- Ref: tasks.md 9.2 (`User declines`, `Interrupted download`: "gives a non-zero result")
- Planned: the tests assert a non-zero result.
- Implemented: `step_tests` assert `StepOutcome::Declined` / `StepOutcome::Interrupted` (and that nothing was saved, and that the downloader was dropped); `main.rs` (`run_recipe_action`) and `commands::outcome_result` turn every outcome but `Done` into an error, hence exit status 1. The exit status itself is not tested.
- Why: `main` is not callable from a test; the step returns the outcome as a value.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted. The spec's non-zero exit is implemented (`run_recipe_action` and `commands::outcome_result` map `Declined`/`Interrupted` to an error, exit 1); the tests assert the outcome value the exit status is derived from. tasks.md 9.2 updated.

## DEV-CLI-5: Converted caveats are the status note cut to 300 characters
- Ref: specs/model-recipe-catalogs "Caveats are carried over", tasks.md 10.2
- Planned: the entry's status note is the caveat.
- Implemented: the note is whitespace-normalised and cut at a word boundary to the recipe limit of 300 characters, ending in `…`. The club-3090 notes are long (often over 1,000 characters), and for `llamacpp/mimo9b-single-vision` the note is a description more than a caveat. The full text stays at the `source` URL.
- Why: a caveat of more than 300 characters is refused by the recipe parser.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted. specs/model-recipes limits each caveat to 300 characters, so a longer note cannot be carried verbatim; cutting at a word boundary with `…` keeps the caveat and the full note stays at `source`. Design D10 updated.

## DEV-CLI-6: Local recipe files are accepted by every reference argument
- Ref: specs/model-recipe-cli "Running with a recipe" (a local recipe file for `--recipe` only)
- Planned: `--recipe` accepts a local file path.
- Implemented: `qmt recipes show|add|pull` accept a local file as well (same resolver), so `qmt recipes show recipes/x.toml` works; docs/core/recipes.md ("The built-in catalog") uses it to check a hand-written recipe.
- Why: one resolver for all commands; no extra code.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted. The spec requires a local file for `--recipe` and forbids it nowhere else; one resolver for every reference argument. Design D11 updated.

## DEV-11: `list_provider_names` keeps listing configured providers only
- Ref: tasks.md 13.4 ("visible to `resolve`, `get` and the name listings"), design D15 Risks ("its name listings borrow from it")
- Planned: providers added at run time are visible in the registry's name listings.
- Implemented: `PluginRegistry::list_provider_names() -> Vec<&str>` still returns the configured names (it borrows from `config.providers`, and its callers, among them the profile provider check, mean "configured"). Added providers are listed by new `list_added_provider_names()` and, together with the configured ones, by `all_provider_names() -> Vec<String>`. `resolve` and `get` see added providers.
- Why: changing the return type to owned strings breaks the public API for `querymt-py`, the examples and profile checks, and a locked profile must not see host-added providers.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted. Added providers are visible in name listings (`list_added_provider_names`, `all_provider_names`), `resolve` and `get`, which is what 13.4 asks; keeping `list_provider_names` to the configuration matches D15 (profile locks and static configuration come from `config.providers` and must not see host-added providers). In review `add_provider` also refuses a name held by a statically registered factory, and `get` does not register a provider removed while it loaded. Design D15 and tasks.md 13.4 name the listings.

## DEV-12: Signature policy types live in `plugin::host::config`
- Ref: tasks.md 13.3 ("Unit tests in the `oci` module")
- Planned: the signature policy is part of the OCI loader.
- Implemented: `SignaturePolicy` and `SignatureCheck` are defined in `plugin/host/config.rs` (re-exported from `plugin::host`), because `ProviderConfig` carries the policy and is compiled without the `extism_host` feature. `ProviderConfig` also derives `Default`. The tests named in 13.3 are in the `oci` module; `providers_toml_cannot_set_the_signature_policy` is in the config tests. A cached artifact is still loaded without a new signature check (as before for the host signer).
- Why: `ProviderConfig` exists in builds without the OCI loader.
- Contradicts a requirement or design decision: no
- Status: resolved
- Ruling: the location is accepted (D15 places the policy on `ProviderConfig`, which compiles without `extism_host`; `ProviderConfig: Default` changes no parsing). The cached-artifact part is resolved in review, because specs/model-recipes "How a trusted artifact is verified when loaded" requires the signature to verify at load for `signer` and `host-signer` entries: `load_cached_or_pull` no longer lets the cache stand in under `SignaturePolicy::Signer` before the pull verified the signature (test `pull_with_named_signer_verifies_a_cached_artifact`), and `PluginRegistry::load_and_process_plugin` loads every added provider whose policy is not `DigestOnly` with `force_update`, which verifies before an up-to-date cache is used. Configured plugins keep their cache behaviour. Also fixed: a named signer now uses GitHub's certificate issuer instead of inheriting a host-configured custom issuer. Design D15 and tasks.md 13.3 updated.

## DEV-13: The pinned-reference check is repeated in `querymt-recipes`
- Ref: design D15 ("The `oci://…@sha256:<64 hex>` reference check moves from `crates/agent/src/profiles.rs` next to `ProviderConfig`; profiles and recipes share it"), tasks.md 13.4, 14.1
- Planned: profiles and recipes use one check, the one next to `ProviderConfig`.
- Implemented: the check is `ProviderConfig::parse_pinned_reference` in `querymt` (used by `crates/agent/src/profiles.rs`). `querymt-recipes` has the same rule as a private function (`document::check_pinned_artifact`, and `provider::check_artifact` for the pins file) because it does not depend on `querymt` (a heavy crate with the plugin host).
- Why: depending on `querymt` for one string check would pull the plugin host into the crate `qmt` and the agent already share, and into builds that only need documents.
- Contradicts a requirement or design decision: yes (D15 "profiles and recipes share it")
- Status: resolved
- Ruling: resolved in review. Every build that links `querymt-recipes` (`querymt-agent-runtime`, `querymt-cli`, the `qmt-llama-cpp` test) already links `querymt` with more features, so `querymt-recipes` now depends on `querymt` with `default-features = false, features = ["plugin_host"]` (light: serde, toml, dirs; hakari unchanged) and both `document::check_pinned_artifact` and `provider::check_artifact` call `ProviderConfig::parse_pinned_reference`, keeping their messages. The shared rule now also refuses an image with an empty path segment (`oci://ghcr.io/@sha256:…`), for profiles and recipes alike. Design D1 lists the dependency; tasks.md 13.4 says recipes use the check.
