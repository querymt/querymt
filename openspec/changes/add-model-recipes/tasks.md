# Tasks

Notation:
- Scenarios are cited as `<capability> / <Scenario name>`. Each has one test named after it in snake_case (`Card too small` → `card_too_small`), in the module the task names, asserting the THEN outcome through the production code path.
- `RECIPES` = `cargo nextest run -p querymt-recipes`.
- `COMMON` = `cargo nextest run -p querymt-provider-common`.
- `SERVICES` = `cargo t-services`. `RUNTIME` = `cargo t-runtime`. `GPUI` = `cargo t-gpui`.
- `CLI` = `cargo nextest run -p querymt-cli`.
- `LLAMA` = `cargo nextest run -p qmt-llama-cpp --no-default-features --features native`.
- `PY` = `uv run --with pytest --with pyyaml pytest scripts/recipes -q`.
- No test downloads a model or calls a real host. HTTP, the Hugging Face cache, downloads and machine facts are passed in, so tests use fakes and temporary folders. The one live check is ignored and runs only with `QMT_RUN_LIVE_RECIPES=1`.

## 1. Package setup

- [x] 1.1 Create `crates/recipes` (package `querymt-recipes`) with the empty modules of design D1 and the dependencies listed there (`reqwest` with `default-features = false`, features `rustls`). Add it to `members` and `default-members` in the root `Cargo.toml`. Verify `cargo check -p querymt-recipes` succeeds.
- [x] 1.2 Run `cargo hakari generate` and `cargo hakari manage-deps`. Verify `cargo hakari verify` passes and `cargo check -p querymt-cli` still succeeds.
- [x] 1.3 Verify no provider crate and not `querymt-gpui` depends on the new crate: `cargo tree -i querymt-recipes --workspace --depth 1 -e normal,build` lists no `qmt-*` package and no `querymt-gpui`. Development dependencies are permitted (the 2.4 test needs one in `qmt-llama-cpp`).

## 2. Recipe document (`querymt-recipes`: `document`, `allowed`)

- [x] 2.1 Implement the document types, limits and identity, status, model and companion-file validation. Tests in `document::tests`. Covers:
  - `model-recipes / Minimal recipe is valid`, `Id with invalid characters refused`, `Newer format refused`, `Oversized document refused`;
  - `model-recipes / Caveats status without a caveat refused`, `Unknown status refused`;
  - `model-recipes / Unsupported provider refused`, `Missing model file refused`;
  - `model-recipes / Recipe with projector and shard`, `Size of zero refused`;
  - `model-recipes / Local path refused`, `Quantization tag refused`, `Shard with another extension accepted`;
  - `model-recipes / Unknown top-level key refused`.

  Verify with `RECIPES -E 'test(/^document::tests::/)'`.
- [x] 2.2 Implement the allowed option table and its checks, including value types and the nested `speculative` keys. Tests in `allowed::tests`. Covers:
  - `model-recipes / Sampling options accepted`, `Reasoning options accepted`, `Empty config accepted`;
  - `model-recipes / Context and cache options accepted`;
  - `model-recipes / Load options accepted`, `Draft model without speculative refused`;
  - `model-recipes / System prompt refused`, `File path option refused`, `Draft model path inside speculative refused`, `Wrong value type refused`.

  Verify with `RECIPES -E 'test(/^allowed::tests::/)'`.
- [x] 2.3 Implement variants, effective options (design D3: `model`, `mmproj_path`, `shards`, `speculative.model`), model ids, `[requires]`, `[[measured]]` and the digest. Tests in `document::variant_tests`. Covers:
  - `model-recipes / Variant replaces sampling options`, `Recipe used without a variant`, `Duplicate variant id refused`, `Unknown variant requested`;
  - `model-recipes / Model id of a recipe`, `Model id of a variant`;
  - `model-recipes / Single-card requirement`, `GPU count without memory refused`;
  - `model-recipes / Measured entry is shown` (the parsed recipe's details data lists the entry), `Measured entry without hardware refused`;
  - `model-recipes / Digest follows content`.

  Verify with `RECIPES -E 'test(/^document::variant_tests::/)'`.
- [x] 2.4 Add a test to `qmt-llama-cpp` (dev-dependency on `querymt-recipes`) that builds a recipe setting every allowed key and parses its effective options as `LlamaCppConfig` (design D2). Verify with `LLAMA -E 'test(/recipe_allowed_options_parse_as_provider_config/)'`.
- [x] 2.5 Write `docs/docs/core/recipes.md`: what a recipe is, every field with type, default and limits, the allowed options, variants, an annotated example. Add it to `docs/mkdocs.yml`. Add a test that parses the page's example: verify with `RECIPES -E 'test(/documented_recipe_example_is_valid/)'`.

## 3. References, links and saved recipes (`querymt-recipes`: `reference`, `store`)

- [x] 3.1 Implement reference parsing, the `qmt://recipe/` encoding and the URL fetch behind a transport trait (HTTPS only, HTTPS-only redirects, 10-second limit, 32 KiB cap, GitHub file page rewrite). Tests in `reference::tests` with a fake transport. Covers:
  - `model-recipes / Plain HTTP refused`;
  - `model-recipes / Recipe fetched from a URL`, `GitHub file page is read as the file`, `Response is not a recipe`, `Host does not answer in time`;
  - `model-recipes / Link round trip`, `Truncated link`.

  Verify with `RECIPES -E 'test(/^reference::tests::/)'`.
- [x] 3.2 Implement saved recipes in `<config_dir>/recipes` (the folder is a parameter) and id lookup over saved recipes and catalogs. Tests in `store::tests` with a temporary folder. Covers:
  - `model-recipes / Id found in saved recipes first`, `Unknown id`;
  - `model-recipes / Saved recipe is found by id`, `Invalid file in the folder`, `File name differs from id`;
  - `model-recipes / Different recipe with a saved id`, `Same recipe saved twice`.

  Verify with `RECIPES -E 'test(/^store::tests::/)'`.
- [x] 3.3 Document references, links and the saved-recipes folder in `docs/docs/core/recipes.md` ("Getting and sharing recipes"). Verify the page names all three reference kinds and the folder.

## 4. Files, covering and machine fit (`querymt-provider-common`, `querymt-recipes`: `files`, `machine`, `resolve`)

- [x] 4.1 Add `cached_hf_file` and the async `download_hf_files` (one total over all files, optional revision, optional total hint) to `querymt-provider-common`. Unit-test the progress totalling with a fake per-file download. Verify with `COMMON -E 'test(/download_hf_files_reports_one_total|cached_hf_file_finds_a_cached_file/)'`, then `cargo fmt -p querymt-provider-common -- --check` and `cargo clippy -p querymt-provider-common --all-targets -- -D warnings`.
- [x] 4.2 Implement a recipe's file list and its `ready` / `missing` state against a cache root passed in. Tests in `files::tests`. Covers `model-recipes / All files cached`, `Projector not cached`, `Later split part not cached`. Verify with `RECIPES -E 'test(/^files::tests::/)'`.
- [x] 4.3 Implement machine facts (RAM through `sysinfo`; GPUs on Apple silicon and through `nvidia-smi`, design D8) and the fit, with the facts passed in for tests. Tests in `machine::tests`. Covers:
  - `model-recipes / Card too small`, `Not enough cards`, `Nominal size meets the requirement`, `GPU memory cannot be read`, `Recipe without requirements`;
  - `model-recipes / Mac with enough memory`, `Mac with too little memory`, `Two-card recipe on a Mac`.

  Also unit-test the `nvidia-smi` output parser with two sample outputs. Verify with `RECIPES -E 'test(/^machine::tests::/)'`.
- [x] 4.4 Implement which cached files a recipe covers and the default recipe of a file. Tests in `resolve::tests`. Covers `model-recipes / Recipe covers a cached file`, `Other quantization is not covered`, `Fitting recipe is the default`, `Saved recipe is the default`. Verify with `RECIPES -E 'test(/^resolve::tests::/)'`.
- [x] 4.5 Add an ignored live test `live_download_and_cancel` that downloads a file of a few kilobytes from Hugging Face with `download_hf_files` and aborts a second download midway; it skips unless `QMT_RUN_LIVE_RECIPES=1`. Verify it is skipped in `RECIPES`, and passes with `QMT_RUN_LIVE_RECIPES=1 RECIPES --run-ignored only -E 'test(/live_download_and_cancel/)'`.

## 5. Catalogs (`querymt-recipes`: `catalog`)

- [x] 5.1 Implement the catalog document and per-entry validation. Tests in `catalog::tests`. Covers `model-recipe-catalogs / Catalog with two recipes`, `Newer catalog format`, `One entry sets a forbidden option`, `Duplicate id in a catalog`. Verify with `RECIPES -E 'test(/^catalog::tests::/)'`.
- [x] 5.2 Implement `recipes/sources.toml` (`builtin`, `[[source]]` with `name` and `url`) with default, accepted-value and rejected-value parse tests. Tests in `catalog::sources_tests`. Covers `model-recipe-catalogs / No sources file`, `Extra source after the built-in`, `Built-in catalog turned off`, `Source with a plain HTTP URL`, `Reserved source name`. Verify with `RECIPES -E 'test(/^catalog::sources_tests::/)'`.
- [x] 5.3 Create `recipes/catalog.json` with no recipes (`{"format":1,"name":"querymt","recipes":[]}`) and embed it. Implement cached copies, the 24-hour refresh through the transport trait, and the fallback to the embedded copy. Tests in `catalog::refresh_tests` with a fake transport and a temporary folder. Covers:
  - `model-recipe-catalogs / Fresh copy is not fetched`, `Stale copy is refreshed`, `Fetch fails`, `Fetched catalog is broken`;
  - `model-recipe-catalogs / First run without network`, `Fetched copy replaces the carried one`.

  Verify with `RECIPES -E 'test(/^catalog::refresh_tests::/)'`.
- [x] 5.4 Implement building a catalog from a folder, and the check against an existing file. Tests in `catalog::pack_tests`. Covers `model-recipe-catalogs / Folder with valid recipes`, `Invalid recipe fails the build`, `Same folder gives the same bytes`. Verify with `RECIPES -E 'test(/^catalog::pack_tests::/)'`.
- [x] 5.5 Document catalogs in `docs/docs/core/recipes.md` ("Catalogs"): the JSON document, `sources.toml` with every key, type and default, refresh and offline behaviour, how to publish one. Verify the page's `sources.toml` example parses: `RECIPES -E 'test(/documented_sources_example_parses/)'`.
- [x] 5.6 Run `cargo fmt -p querymt-recipes -- --check` and `cargo clippy -p querymt-recipes --all-targets -- -D warnings`. Verify both pass.

## 6. Sampling defaults for local providers (`querymt-agent-services`, `querymt-agent-runtime`)

- [x] 6.1 Give `ModelDefaults::for_model` the provider's factory name and return no name-based temperature, top-p or top-k for `llama_cpp` and `mistralrs` (design D13). Pass `binding.factory.name()` from `resolve_provider_config`. Update the existing tests in `model_heuristics.rs`. Covers `model-recipe-sessions / Local Qwen model without a recipe`, `Hosted Qwen model keeps its default` (in `querymt-agent-services`) and `model-recipe-sessions / Provider with another configured name` (in `querymt-agent-runtime`, through `resolve_provider_config` with a provider named `local` whose factory is `llama_cpp`). Verify with `SERVICES -E 'test(/local_qwen_model_without_a_recipe|hosted_qwen_model_keeps_its_default/)'` and `RUNTIME -E 'test(/provider_with_another_configured_name/)'`.
- [x] 6.2 Run `cargo fmt -p querymt-agent-services -- --check` and `cargo cl-services`. Verify both pass.

## 7. Recipes as models in the agent (`querymt-agent-protocol-types`, `querymt-agent-runtime`)

- [x] 7.1 Add `recipe` and `default_recipe` to `ModelEntry`, and build recipe and variant entries in `enumerate_local_catalog` through a recipe resolver (`session/recipes.rs`, design D4–D6) that tests construct with a temporary recipes folder, a temporary cache root and fixed machine facts. Tests in `session::recipes::list_tests`. Covers:
  - `model-recipe-sessions / Recipe with one variant`, `llama.cpp provider not configured`;
  - `model-recipe-sessions / Recipe that is not downloaded`, `Recipe that does not fit`;
  - `model-recipe-sessions / Covered cached file`, `Covering recipe lacks its projector`.

  Verify with `RUNTIME -E 'test(/session::recipes::list_tests::/)'`.
- [x] 7.2 Add `model_id` to `AgentEventKind::ProviderChanged` (optional, omitted when absent) and make `model_config_option` use the binding's model id. Add a test that an event stored without the field still deserializes. Covers `model-recipe-sessions / Model option after picking a recipe`, `Session loaded later`. Verify with `RUNTIME -E 'test(/model_option_after_picking_a_recipe|session_loaded_later/)'` and `cargo nextest run -p querymt-agent-protocol-types -E 'test(/provider_changed_without_model_id_deserializes/)'`.
- [x] 7.3 Resolve recipe model ids in `apply_model_selection` before the current-binding shortcut and select with explicit parameters. Tests use a recording provider factory registered as `llama_cpp` and assert the configuration it receives; `Provider options the recipe does not set are kept` asserts the merge of a provider static configuration through `resolve_provider_config`, because a statically registered factory has no static configuration. Tests in `session::recipes::select_tests`. Covers:
  - `model-recipe-sessions / Session runs the recipe's options`, `Provider options the recipe does not set are kept`, `Variant is applied`, `Reasoning effort is kept`;
  - `model-recipe-sessions / Recipe removed while a session uses it`, `Recipe changed and picked again`;
  - `model-recipe-sessions / Weights are missing`, `Unknown recipe id`, `Recipe on another node`.

  Verify with `RUNTIME -E 'test(/session::recipes::select_tests::/)'`.
- [x] 7.4 Redirect a cached file's model id to its default recipe, except for the profile's own model. Tests in `session::recipes::cached_tests`. Covers `model-recipe-sessions / Cached file with a ready recipe`, `Cached file without a recipe`, `Profile model keeps its parameters`. Verify with `RUNTIME -E 'test(/session::recipes::cached_tests::/)'`. Update `selection_params_drops_profile_parameters_for_other_model` only if its premise changed, and verify it passes.
- [x] 7.5 Run `cargo check -p querymt-agent-session-core` and `cargo check -p querymt-agent-core` (both depend on the protocol types). Verify both succeed.

## 8. Recipe methods and downloads in the agent (`querymt-agent-runtime`)

- [x] 8.1 Add `querymt/recipes/preview`, `add`, `get` and `remove` to the extension dispatch (`agent/handle/ext.rs`), with the fake transport of group 3. Tests in `agent::handle::ext_recipes::tests`. Covers:
  - `model-recipe-sessions / Preview of a recipe URL`, `Preview of an invalid recipe`, `Preview without the provider`;
  - `model-recipe-sessions / Add after preview`, `Document changed since the preview`, `Id already saved`;
  - `model-recipe-sessions / Link of a saved recipe`, `Remove a saved recipe`, `Remove a catalog recipe`.

  Verify with `RUNTIME -E 'test(/agent::handle::ext_recipes::tests::/)'`.
- [x] 8.2 Implement the download service (design D7): one download at a time, cancel by aborting, the free-space check, throttled `querymt/recipes/downloadProgress`, and a model list refresh on completion. Tests use a fake downloader that emits scripted progress, and a fake free-space reading. Tests in `agent::recipe_downloads::tests`. Covers:
  - `model-recipe-sessions / Start a download`, `Download of a ready recipe`, `Second recipe while one downloads`;
  - `model-recipe-sessions / Volume too full`;
  - `model-recipe-sessions / Progress during a download`, `Download completes`, `Download fails`;
  - `model-recipe-sessions / Client connects during a download`;
  - `model-recipe-sessions / Cancel a running download`, `Cancel when nothing downloads`.

  Also test that at most 4 progress notifications per second are sent and that the final one always is. Verify with `RUNTIME -E 'test(/agent::recipe_downloads::tests::/)'`.
- [x] 8.3 Advertise the methods and the notification in `control/capabilities.rs`. Covers `model-recipe-sessions / Capabilities list the recipe methods`. Verify with `RUNTIME -E 'test(/capabilities_list_the_recipe_methods/)'`.
- [x] 8.4 Re-read saved recipes on `querymt/refreshModels` and refresh stale catalogs in the background, announcing a changed list. Covers `model-recipe-sessions / Recipe file added by hand`, `Catalog fetched in the background`. Verify with `RUNTIME -E 'test(/recipe_file_added_by_hand|catalog_fetched_in_the_background/)'`.
- [x] 8.5 Document the agent side in `docs/docs/core/recipes.md` ("Recipes in the agent"): the `recipe` object on model entries, each method with parameters, result and error values, the progress notification. Verify the page lists all six methods and the notification.
- [x] 8.6 Run `cargo fmt -p querymt-agent-runtime -- --check` and `cargo cl-runtime`. Verify both pass.

## 9. `qmt` (`querymt-cli`)

- [x] 9.1 Add `--recipe/-r`, `--variant`, `--no-recipe` and `--yes/-y`, and plan a run as a value (provider, parameters in precedence order, whether to ask, what to save and download) that `main.rs` executes (design D11). Tests in `recipes::plan_tests` assert the plan. Covers:
  - `model-recipe-cli / Prompt with a ready recipe`, `Chat with a recipe`, `Recipe together with a model`, `llama.cpp provider not configured`;
  - `model-recipe-cli / Variant by flag`, `Variant in the id`, `Variant the recipe lacks`;
  - `model-recipe-cli / Flag replaces a recipe option`, `Option flag replaces a recipe option`;
  - `model-recipe-cli / Catalog recipe that is ready`;
  - `model-recipe-cli / Piped prompt with a missing download`, `Piped prompt with a ready recipe`;
  - `model-recipe-cli / Recipe that does not fit`.

  Verify with `CLI -E 'test(/recipes::plan_tests::/)'`.
- [x] 9.2 Implement the shared "summary, one question, save, download" step with injected input, output and downloader, the one-line progress display, and stopping on Ctrl+C. Tests in `recipes::step_tests`. Covers:
  - `model-recipe-cli / New recipe from a URL`, `User declines`, `Yes flag`;
  - `model-recipe-cli / Progress on a terminal` (the progress line's text for two files), `Interrupted download` (a cancel signal stops the fake downloader; the step returns `Interrupted`, and `Declined` for the declined question, which `main.rs` and `commands::outcome_result` turn into exit status 1).

  Verify with `CLI -E 'test(/recipes::step_tests::/)'`.
- [x] 9.3 Apply a matching recipe to an explicit llama.cpp model. Tests in `recipes::match_tests`. Covers `model-recipe-cli / Explicit model with a covering recipe`, `Recipe turned off`, `Local file path`. Verify with `CLI -E 'test(/recipes::match_tests::/)'`.
- [x] 9.4 Implement `qmt recipes list`, `show`, `add`, `pull`, `remove`, with `--json`, `--all`, `--replace`. Tests in `recipes::command_tests` run each command against temporary folders and capture stdout and stderr. Covers:
  - `model-recipe-cli / Default list`, `List everything`, `Catalog host unreachable`, `Invalid saved file`;
  - `model-recipe-cli / Show a recipe from a link`, `Show an invalid recipe`;
  - `model-recipe-cli / Add from a URL`, `Add over a different saved recipe`, `Pull a catalog recipe`, `Remove a catalog recipe`.

  Verify with `CLI -E 'test(/recipes::command_tests::/)'`.
- [x] 9.5 Implement `qmt recipes export`, `init`, `pack`, `update` and `sources`. Tests in `recipes::authoring_tests`. Covers:
  - `model-recipe-cli / Export as a file`, `Export as a link`;
  - `model-recipe-cli / Recipe from options`, `Option recipes cannot set`, `Local model path`;
  - `model-recipe-cli / Pack a folder`, `Catalog out of date`;
  - `model-recipe-cli / Add a catalog`, `Add a URL that is not a catalog`, `Update with one failing catalog`.

  Verify with `CLI -E 'test(/recipes::authoring_tests::/)'`.
- [x] 9.6 Document `--recipe` and every `qmt recipes` command in `docs/docs/cli/index.md`, with the "link to chat" walk-through and the `init` → `export --link` authoring walk-through. Replace the llama.cpp "missing model" help text in `main.rs` with one that also names `qmt recipes`. Verify `qmt recipes --help` and `qmt --help` list the new commands and flags (`cargo run -p querymt-cli -- recipes --help`).
- [x] 9.7 Run `cargo fmt -p querymt-cli -- --check` and `cargo clippy -p querymt-cli --all-targets -- -D warnings`. Verify both pass. Lints that already failed before this change (`chat.rs`, `embed.rs`, `utils.rs`) are fixed without behaviour change.

## 10. Seed catalog from club-3090 (`scripts/recipes`, `recipes/`)

- [x] 10.1 Read `scripts/lib/profiles/registry.yaml`, one model profile and three llama.cpp compose files in a club-3090 checkout, and write the field mapping (registry keys, weights keys, llama-server flags → recipe fields, ignored serving flags) as a table at the top of `scripts/recipes/club3090.py`. Build a small fixture tree under `scripts/recipes/testdata/club3090/` that has: a mainline llama.cpp entry, a vLLM entry, a deprecated entry, a dual-card entry, a production-with-caveats entry, an entry with two sampler rows, one with an unmapped flag and one with a patched chat template. Verify the fixture loads with the script's reader (`PY -k fixture_loads`).
- [x] 10.2 Implement the converter and its report (design D10). Tests in `scripts/recipes/test_club3090.py`, named `test_<scenario in snake_case>`. Covers:
  - `model-recipe-catalogs / Mainline llama.cpp entry is converted`, `vLLM entry is not converted`, `Deprecated entry is not converted`;
  - `model-recipe-catalogs / Origin of a converted recipe`, `Caveats are carried over`;
  - `model-recipe-catalogs / Options of a single-card entry`, `Requirements of a dual-card entry`;
  - `model-recipe-catalogs / Thinking by default`;
  - `model-recipe-catalogs / Option without a counterpart`, `Patched chat template`.

  Verify with `PY`.
- [x] 10.3 Run the converter on the current club-3090 `master`, commit the recipes under `recipes/club-3090/`, the report, and `recipes/NOTICE` (Apache-2.0 credit and the converted commit). Build `recipes/catalog.json` with `qmt recipes pack recipes/ -o recipes/catalog.json --name querymt`. Add the test `repository_catalog_is_current` to `querymt-recipes` that runs the pack check on the repository folder. Verify with `RECIPES -E 'test(/repository_catalog_is_current/)'`, and that the report lists every skipped entry with a reason.
- [ ] 10.4 Smoke-test by hand: on a machine with a 24 GB NVIDIA card or an Apple silicon Mac with enough memory, run one converted recipe with `qmt -r <id> "hello"` and its variant, and confirm the model loads and answers. Record the recipe id, the machine and the result in the pull request. This is a manual check because it downloads a model.
- [x] 10.5 Document the seed catalog in `docs/docs/core/recipes.md` ("The built-in catalog"): where the recipes come from, how to re-run the converter, how to add a hand-written recipe. Verify the documented commands run as written against the fixture tree.

## 11. QueryMT Desktop (`querymt-gpui`)

- [x] 11.1 Read `recipe` and `default_recipe` from `store::Model` (accessors over `raw`), track `querymt/recipes/downloadProgress` per agent, and gate everything on `supports_method("querymt/recipes/preview")`. Add the "Recipes" group and recipe rows to `ModelPicker`, and drop covered cached rows. Tests in `src/ui/model_picker.rs` tests (`recipes` module), with a stub agent as the existing picker tests use. Covers:
  - `model-picker / Ready and downloadable recipes`, `Recipe that does not fit and is not downloaded`, `Ready recipe that does not fit`, `Agent without recipes`;
  - `model-picker / Row of a recipe that is not downloaded`, `Row of a production recipe that is ready`, `Row of a variant`;
  - `model-picker / Covered file`, `File without a recipe`, `Agent without recipe support`;
  - `model-picker / Search by model file`, `Variant found by search`, `Recipe that does not fit found by search`.

  Verify with `GPUI -E 'test(/model_picker::.*recipes::/)'`.
- [x] 11.2 Implement Enter on a recipe row, the pending pick that completes when the download does, cancel (button and Cmd/Ctrl+Backspace, captured by the picker's search wrapper, design D12), row problems, and the notification when the picker is closed. Tests in the same picker module (`recipe_downloads`) and `src/store` tests for the pending pick. Covers:
  - `model-picker / Pick a ready recipe`, `Start a download`, `Enter while downloading`;
  - `model-picker / Download completes with the picker open`, `Picker closed during the download`, `Another model chosen meanwhile`;
  - `model-picker / Cancel with the keyboard`, `Cancel with the button`;
  - `model-picker / Download fails`, `Not enough disk space`, `Second recipe while one downloads`;
  - `model-picker / Completed in the background`, `Failed in the background`.

  Verify with `GPUI -E 'test(/recipe_downloads::/)'`.
- [x] 11.3 Implement the pasted-reference preview (300 ms debounce, one request at a time, a newer query drops the older answer) and Enter on it. Tests in the picker module (`recipe_preview`). Covers:
  - `model-picker / Paste a recipe URL`, `Paste a recipe link`, `URL is not a recipe`, `Recipe sets a forbidden option`;
  - `model-picker / Add and download`, `Add and use`, `Different recipe saved under the id`, `Recipe already saved`.

  Also test that the answer to an older query is not shown. Verify with `GPUI -E 'test(/recipe_preview::/)'`.
- [x] 11.4 Implement recipe details in the main window's picker (Cmd/Ctrl+I, the row's details button, variants as rows, "Copy link", "Copy as TOML", "Remove" with the in-place confirmation). Tests in the picker module (`recipe_details`). Covers:
  - `model-picker / Open and leave details`, `Details list the options`, `Quick panel`;
  - `model-picker / Pick a variant`, `Variant lists what it changes`;
  - `model-picker / Copy the link`, `Remove a saved recipe`, `Catalog recipe`.

  `Quick panel` is tested in `quick::tests::recipe_details`, which has the quick panel's test rig. Verify with `GPUI -E 'test(/recipe_details::/)'`.
- [ ] 11.5 Run the Design review checklist and the Accessibility checklist of the GPUI Kit Design Guides against the picker in a real window, in the light and a dark theme and at the minimum window size: every state is in words, focus returns to the search field after details and after a cancel, long titles and file names truncate without moving the state text. Record the result in the pull request. This is a manual check of rendering.
- [x] 11.6 Update `crates/querymt-gpui/knowledge/ui.md` (model picker section: the Recipes group, preview and details states, the pending pick, what is gated on capabilities) and `knowledge/quick-panel.md` (recipes in the model sheet, no details). Verify both pages name the store fields and picker states added here.
- [x] 11.7 Run `cargo fmt -p querymt-gpui -- --check`, `cargo cl-gpui` and `cargo check -p querymt-gpui --target wasm32-unknown-unknown`. Verify all three pass.

## 12. Integration checks

- [x] 12.1 Add `CHANGELOG.md` entries under "Unreleased": "Added" for recipes (`qmt`, agent methods, Desktop), and "Changed" with **BREAKING** for the three behaviour changes of proposal.md (matching recipe on an explicit `qmt` model, default recipe for a picked cached file, no name-based sampling defaults for local providers), each with how to get the old behaviour. Verify the three entries name `--no-recipe`, removing the recipe, and setting the option explicitly.
- [x] 12.2 Build and test the downstream packages: `cargo t-agent --no-run`, `cargo check -p querymt-mobile-ffi`, and `cargo check -p querymt-agent-py` with `PYO3_PYTHON` set to Python 3.10 or newer. Verify each succeeds.
- [x] 12.3 Run `scripts/generate-types.sh` and verify no checked-in generated file is left out of date (`git status` shows the regenerated files or nothing).
- [ ] 12.4 End to end by hand, with the agent and Desktop built from this change: paste a recipe link into the model picker on the Start page, add and download a small GGUF recipe, send a prompt, switch to a variant in the details, and copy the link back out; then run the same recipe with `qmt -r <id>`. Record the result in the pull request. This is a manual check because it downloads a model.
- [x] 12.5 Run `openspec validate add-model-recipes --strict` and verify it reports the change as valid.

## Workflow follow-up

- Decide whether the built-in catalog moves to its own repository; only the default URL changes.
- Plan the follow-ups named in proposal.md Non-goals: other engines, recipes from mesh peers, workspace recipes, GGUF sampling metadata.
- Archive the change after review.
