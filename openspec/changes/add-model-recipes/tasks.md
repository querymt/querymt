# Tasks

Notation:
- Scenarios are cited as `<capability> / <Scenario name>`. Each has one test named after it in snake_case (`Card too small` → `card_too_small`), in the module the task names, asserting the THEN outcome through the production code path.
- `RECIPES` = `cargo nextest run -p querymt-recipes`.
- `COMMON` = `cargo nextest run -p querymt-provider-common`.
- `SERVICES` = `cargo t-services`. `RUNTIME` = `cargo t-runtime`. `GPUI` = `cargo t-gpui`.
- `CLI` = `cargo nextest run -p querymt-cli`.
- `LLAMA` = `cargo nextest run -p qmt-llama-cpp --no-default-features --features native`.
- `PY` = `uv run --with pytest --with pyyaml pytest scripts/recipes -q`.
- `HOST` = `cargo nextest run -p querymt --all-features`.
- No test downloads a model or calls a real host. HTTP, the Hugging Face cache, downloads, OCI registries, signature checks and machine facts are passed in, so tests use fakes and temporary folders. The one live check is ignored and runs only with `QMT_RUN_LIVE_RECIPES=1`.
- Groups 1 to 12 built recipes for one provider found by name. Groups 13 to 19 replace that with provider types and pinned builds (design D14, D15). Where a group 13 to 19 task says a scenario is "updated", the test of that name from groups 1 to 12 is changed to the scenario's current text.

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
- [x] 10.4 Smoke-test by hand: on a machine with a 24 GB NVIDIA card or an Apple silicon Mac with enough memory, run one converted recipe with `qmt -r <id> "hello"` and its variant, and confirm the model loads and answers. Record the recipe id, the machine and the result in the pull request. This is a manual check because it downloads a model.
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
- [x] 11.5 Run the Design review checklist and the Accessibility checklist of the GPUI Kit Design Guides against the picker in a real window, in the light and a dark theme and at the minimum window size: every state is in words (including "Not supported" and "Pinned provider"), focus returns to the search field after details, after a cancel and after the pin confirmation, long titles, file names, provider names and artifact references truncate without moving the state text. Record the result in the pull request. This is a manual check of rendering; run it after group 18.
- [x] 11.6 Update `crates/querymt-gpui/knowledge/ui.md` (model picker section: the Recipes group, preview and details states, the pending pick, what is gated on capabilities) and `knowledge/quick-panel.md` (recipes in the model sheet, no details). Verify both pages name the store fields and picker states added here.
- [x] 11.7 Run `cargo fmt -p querymt-gpui -- --check`, `cargo cl-gpui` and `cargo check -p querymt-gpui --target wasm32-unknown-unknown`. Verify all three pass.

## 12. Integration checks

- [x] 12.1 Add `CHANGELOG.md` entries under "Unreleased": "Added" for recipes (`qmt`, agent methods, Desktop), and "Changed" with **BREAKING** for the three behaviour changes of proposal.md (matching recipe on an explicit `qmt` model, default recipe for a picked cached file, no name-based sampling defaults for local providers), each with how to get the old behaviour. Verify the three entries name `--no-recipe`, removing the recipe, and setting the option explicitly.
- [x] 12.2 Build and test the downstream packages: `cargo t-agent --no-run`, `cargo check -p querymt-mobile-ffi`, and `cargo check -p querymt-agent-py` with `PYO3_PYTHON` set to Python 3.10 or newer. Verify each succeeds.
- [x] 12.3 Run `scripts/generate-types.sh` and verify no checked-in generated file is left out of date (`git status` shows the regenerated files or nothing).
- [x] 12.4 End to end by hand, with the agent and Desktop built from this change: paste a recipe link into the model picker on the Start page, add and download a small GGUF recipe, send a prompt, switch to a variant in the details, and copy the link back out; then run the same recipe with `qmt -r <id>`. Record the result in the pull request. This is a manual check because it downloads a model.
- [x] 12.5 Run `openspec validate add-model-recipes --strict` and verify it reports the change as valid.

## 13. Provider types and pinned artifacts in the plugin host (`querymt`, `querymt-utils`)

- [x] 13.1 Spike, before anything else in groups 13 to 19: confirm that a type name with `+` works end to end. Register a static factory named `llama_cpp+probe` and resolve it through `PluginRegistry`; name it in a `factory` key of a `providers.toml`; build a profile provider lock that contains it; pass `fubar/recipe:x@v` and `llama_cpp+probe-3f2a9c1e77b0/recipe:x` through the agent's model id parser. Verify with `HOST -E 'test(/provider_type_with_build_resolves/)'` and `RUNTIME -E 'test(/model_id_with_build_type_round_trips/)'`. If `+` fails anywhere, stop and ask before choosing another separator; record the outcome under design.md Risks.
- [x] 13.2 Add the provider type helper to `querymt-utils`: base and build of `<base>+<build>`, with the character rules of specs/model-recipes "Recipe provider type". Check with `cargo tree -i querymt-utils --workspace --depth 1` which of `querymt-agent-services`, `querymt-agent-runtime`, `querymt-cli` and `querymt-recipes` already depend on it, and add the dependency where it is missing. Unit tests `provider_type_splits_base_and_build`, `provider_type_without_build_has_no_build`, `provider_type_rejects_empty_build`. Verify with `cargo nextest run -p querymt-utils -E 'test(/provider_type_/)'`.
- [x] 13.3 Give the OCI loader a signature policy per pull (design D15): the host's signer (the default, so every existing caller is unchanged), a named signer repository, or digest only, carried on `ProviderConfig` in a field that `providers.toml` cannot set. Add a signature check that fetches no artifact and answers verified, not verified or unchecked. Unit tests in the `oci` module: `pull_with_named_signer_verifies_for_that_signer`, `pull_with_digest_policy_checks_no_signature`, `default_pull_policy_is_the_host_signer`, `signature_check_is_unchecked_when_the_registry_is_unreachable`, and in the config tests `providers_toml_cannot_set_the_signature_policy`. These enable `model-recipes / Confirmed unsigned artifact loads` and `Signature no longer verifies at load`, which 15.5 covers. The policy types live in `plugin::host::config` next to `ProviderConfig` (DEV-12). A pull under a named signer verifies again before a cached artifact is used (`pull_with_named_signer_verifies_a_cached_artifact`), and the registry loads added providers that are not digest-only the same way. Verify with `HOST -E 'test(/pull_with_|default_pull_policy|signature_check_is_unchecked|providers_toml_cannot_set/)'`.
- [x] 13.4 Let `PluginRegistry` take and drop providers at run time (design D15): held apart from `config.providers`, visible to `resolve`, `get` and the name listings (`list_added_provider_names`, `all_provider_names`; `list_provider_names` stays configured-only, DEV-11). Move the `oci://…@sha256:<64 hex>` reference check next to `ProviderConfig` and use it from `crates/agent/src/profiles.rs` and from `querymt-recipes` (DEV-13). Tests `added_provider_resolves`, `added_provider_leaves_config_providers_unchanged`, `removed_provider_no_longer_resolves`. Verify with `HOST -E 'test(/added_provider_|removed_provider_/)'` and that profile pins behave as before with `cargo t-agent -E 'test(/profiles::/)'`.
- [x] 13.5 Run `cargo fmt -p querymt -- --check`, `cargo clippy -p querymt --all-targets --all-features -- -D warnings`, `cargo fmt -p querymt-utils -- --check` and `cargo clippy -p querymt-utils --all-targets -- -D warnings`. Verify all pass.

## 14. Provider type, pin and matching in the recipe document (`querymt-recipes`, `recipes/`)

- [x] 14.1 Replace `model.provider` with the `[provider]` table: `factory` (required, `<base>` or `<base>+<build>`, base `llama_cpp`) and the pin keys `artifact`, `kind`, `features`, `signer`. Update the six recipes under `recipes/club-3090/`, rebuild `recipes/catalog.json` with `qmt recipes pack recipes/ -o recipes/catalog.json --name querymt`, and update the example in `docs/docs/core/recipes.md`. Tests in `document::tests`. Covers:
  - `model-recipes / Minimal recipe is valid` (updated), `Unsupported provider refused` (updated), `Recipe for a patched build accepted`, `Recipe without a provider type refused`, `Malformed provider type refused`;
  - `model-recipes / Pin with a digest accepted`, `Pin by tag refused`, `Signer without an artifact refused`;
  - `model-recipes / Provider key in the model table refused`.

  Verify with `RECIPES -E 'test(/^document::tests::/)'` and `RECIPES -E 'test(/repository_catalog_is_current|documented_recipe_example_is_valid/)'`.
- [x] 14.2 Let a recipe for a build set keys outside the allowed table, and keep the refused keys refused for every recipe (design D2). Tests in `allowed::tests`. Covers `model-recipes / Unknown option in a base recipe refused`, `Build option accepted in a build recipe`, `Refused option in a build recipe`. Verify with `RECIPES -E 'test(/^allowed::tests::/)'`.
- [x] 14.3 Implement which providers run a recipe and the host-added provider's name, from provider types passed in (design D14). Tests in `provider::tests`. Covers:
  - `model-recipes / Provider named freely`, `Base recipe on a patched build`, `Build recipe on the base provider`, `Provider of another engine`, `Pin does not narrow the match`;
  - `model-recipes / Pinned recipe without a configured build`, `Build recipe without a pin or a provider`;
  - `model-recipes / One model id per provider`.

  Verify with `RECIPES -E 'test(/^provider::tests::/)'`.
- [x] 14.4 Implement the support check: effective options of a recipe and of each variant against a provider's JSON Schema passed in, with `jsonschema` (`default-features = false`), naming the first option that fails. Tests in `provider::support_tests`. Covers `model-recipes / Recipe every build supports`, `Option the build lacks`, `Value only the patched build accepts`, `Support unknown before the artifact is fetched`. Extend the `qmt-llama-cpp` test of 2.4 so the recipe that sets every allowed key is `supported` against `LlamaCppConfig`'s own schema. Verify with `RECIPES -E 'test(/^provider::support_tests::/)'` and `LLAMA -E 'test(/recipe_allowed_options_parse_as_provider_config/)'`.
- [x] 14.5 Implement `recipes/providers.toml` and the trust decision, with the signature check behind a trait (fake in tests) and the folder as a parameter. Parse tests for every key: default, accepted value, rejected value. Tests in `provider::pins_tests`. Covers:
  - `model-recipes / Artifact signed by the trusted signer`, `Artifact signed by the signer the recipe names`, `Artifact without a signature`, `Signature cannot be checked`, `Recipe pins a new digest`;
  - `model-recipes / No pins file`, `Trust entry removed by hand`, `Invalid pins file`.

  Verify with `RECIPES -E 'test(/^provider::pins_tests::/)'`.
- [x] 14.6 Make covering and the default recipe per provider (type and option schema passed in), and count the pinned artifact in a recipe's state. Update the four covering tests of 4.4 for the provider argument. Tests in `resolve::tests` and `files::tests`. Covers `model-recipes / File under another engine is not covered`, `Build recipe is the default on its build`, `Unsupported recipe does not cover`, `Pinned artifact not fetched`. Verify with `RECIPES -E 'test(/^resolve::tests::|^files::tests::/)'`.
- [x] 14.7 Document in `docs/docs/core/recipes.md`: "Provider types" (base and build, how a patched build names itself, which providers run a recipe, "not supported"), "Pinned builds" (the pin keys, when a pin is used, trust, `recipes/providers.toml` with every key, type and default). Add a test that parses the page's `providers.toml` example. Verify with `RECIPES -E 'test(/documented_pins_example_parses/)'`.
- [x] 14.8 Run `cargo fmt -p querymt-recipes -- --check` and `cargo clippy -p querymt-recipes --all-targets -- -D warnings`. Verify both pass.

## 15. Recipes per provider and pinned builds in the agent (`querymt-agent-services`, `querymt-agent-runtime`)

- [x] 15.1 Compare the base of a provider's type wherever the type was compared with a literal: cached GGUF listing and name-based sampling defaults (design D13, D14). Covers `model-recipe-sessions / Cached files under a patched build` (in `querymt-agent-runtime`, `model_registry` tests) and `Patched build gets no name-based defaults` (in `querymt-agent-services`). Verify with `RUNTIME -E 'test(/cached_files_under_a_patched_build/)'` and `SERVICES -E 'test(/patched_build_gets_no_name_based_defaults/)'`.
- [x] 15.2 List each recipe under every provider that runs it, from a map of provider name to type and option schema; add `provider_type`, `support`, `support_reason` and `pin` to the recipe summary and `takes_recipes` to cached entries; list only recipes under a host-added provider. Remove `llama_provider_name` and `LLAMA_FACTORY`. Tests in `session::recipes::list_tests`. Covers:
  - `model-recipe-sessions / llama.cpp provider not configured` (updated), `Recipe under two providers`, `Build recipe listed only under its build`, `Pinned recipe under a host-added provider`;
  - `model-recipe-sessions / Recipe a build does not support`, `Pinned recipe not yet trusted`, `Recipe on a configured provider`;
  - `model-recipe-sessions / No cached files under a host-added provider`, `Build configured after a pin was trusted`;
  - `model-recipe-sessions / Cached file under llama.cpp`, `Cached file under another engine`.

  Verify with `RUNTIME -E 'test(/session::recipes::list_tests::/)'`.
- [x] 15.3 Refuse a recipe selection its provider cannot run. Tests in `session::recipes::select_tests`. Covers `model-recipe-sessions / Recipe the build does not support is refused`, `Untrusted pin is refused`, `Provider of another type is refused`. Verify with `RUNTIME -E 'test(/session::recipes::select_tests::/)'`.
- [x] 15.4 Return `targets` from `querymt/recipes/preview`, `get` and `add`, add `querymt/recipes/trustProvider` with the fake signature check of 14.5, and advertise it. Tests in `agent::handle::ext_recipes::tests`. Covers:
  - `model-recipe-sessions / Preview without the provider` (updated), `Add after preview` (updated), `Targets of a recipe two providers run`, `Targets of a pinned recipe`;
  - `model-recipe-sessions / Trust without confirmation`, `Confirmation required`, `Trust after confirmation`, `Artifact no recipe pins`;
  - `model-recipe-sessions / Capabilities list the recipe methods` (updated).

  Verify with `RUNTIME -E 'test(/agent::handle::ext_recipes::tests::/)'` and `RUNTIME -E 'test(/capabilities_list_the_recipe_methods/)'`.
- [x] 15.5 Register trusted pins as providers at start-up and on `querymt/refreshModels` (design D15), fetch the pinned artifact first in a recipe's download with `phase = "provider"`, compare the reported type after the first load, and register none in a profile with locked providers. Tests use a fake artifact fetcher and recording factories, in `agent::recipe_downloads::tests` and `session::recipes::pin_tests`. Covers:
  - `model-recipe-sessions / Download fetches the pinned artifact first`, `Download for an untrusted pin`, `Fetched artifact reports another type`;
  - `model-recipes / Artifact reports another type`, `Confirmed unsigned artifact loads`, `Signature no longer verifies at load`;
  - `model-recipe-sessions / Session on a pinned build loaded later`, `Trust withdrawn while a session uses the pin`;
  - `model-recipe-sessions / Profile with locked providers`.

  The fakes are a `PinLoader` (`FakeLoader`) that stands a recording factory under the host-added name with `PluginRegistry::register_static_as`, and a `SignatureChecker` (DEV-14). Verify with `RUNTIME -E 'test(/agent::recipe_downloads::tests::|session::recipes::pin_tests::/)'`.
- [x] 15.6 Update `docs/docs/core/recipes.md` ("Recipes in the agent"): the new fields of the `recipe` object, `takes_recipes`, `targets`, `querymt/recipes/trustProvider` with parameters, result and error values, the new selection and download errors, `phase` in the progress notification. Verify the page lists all seven methods and every `error` value of specs/model-recipe-sessions.
- [x] 15.7 Run `cargo fmt -p querymt-agent-services -- --check`, `cargo cl-services`, `cargo fmt -p querymt-agent-runtime -- --check` and `cargo cl-runtime`. Verify all pass. Lints that failed before this change with other feature sets are silenced with targeted `#[allow]`s, without behaviour change (DEV-18).

## 16. Provider choice and pinned builds in `qmt` (`querymt-cli`)

- [x] 16.1 Choose the provider for `--recipe` by type, allow `--recipe` with `--provider`, and fail on a build that does not support the recipe (design D11). Remove `llama_provider` in `recipes/plan.rs` and the provider-name check in `main.rs`. Tests in `recipes::plan_tests`. Covers `model-recipe-cli / llama.cpp provider not configured` (updated), `Recipe together with a model` (updated), `One provider runs the recipe`, `Two providers run the recipe`, `Provider chosen with a flag`, `Provider of another type chosen`, `Recipe the chosen build does not support`. `qmt recipes pull` decides whether a pin is needed the same way (`pull_uses_a_configured_build_without_a_factory_key` in `recipes::command_tests`, DEV-20). Verify with `CLI -E 'test(/recipes::plan_tests::/)'`.
- [x] 16.2 Add `--trust-provider` and the separate question about a pinned build, with the signature check and the artifact fetch injected. Tests in `recipes::step_tests`. Covers `model-recipe-cli / Pin confirmed at the terminal`, `Yes flag does not trust a pin`, `Trust flag with the digest`, `Trust flag with another digest`, `Pin without a terminal`, `Pin signed by the trusted signer`. Verify with `CLI -E 'test(/recipes::step_tests::/)'`.
- [x] 16.3 Show provider facts in `qmt recipes list` and `show`, and add `--type` to `qmt recipes init`. Tests in `recipes::command_tests` and `recipes::authoring_tests`. Covers `model-recipe-cli / List shows the provider type`, `Show names the providers that run it`, `Show a pinned recipe`, `Default provider type`, `Recipe for a patched build`. Verify with `CLI -E 'test(/recipes::command_tests::|recipes::authoring_tests::/)'`.
- [x] 16.4 Update `docs/docs/cli/index.md`: `--recipe` with `--provider`, what happens with several providers, `--trust-provider`, `qmt recipes init --type`. Verify `cargo run -p querymt-cli -- --help` lists `--trust-provider` and `cargo run -p querymt-cli -- recipes init --help` lists `--type`.
- [x] 16.5 Run `cargo fmt -p querymt-cli -- --check` and `cargo clippy -p querymt-cli --all-targets -- -D warnings`. Verify both pass.

## 17. Converter (`scripts/recipes`)

- [x] 17.1 Write `[provider]` with `factory = "llama_cpp"` in every converted recipe instead of `model.provider`. Covers `model-recipe-catalogs / Provider type of a converted recipe` (`test_provider_type_of_a_converted_recipe`). Verify with `PY`, and that running the converter on the committed club-3090 commit reproduces the files 14.1 changed (`git diff --exit-code recipes/club-3090`).

## 18. QueryMT Desktop (`querymt-gpui`)

- [x] 18.1 Read `provider_type`, `support`, `support_reason`, `pin` and `takes_recipes` in `store/recipes.rs`; show the provider on rows of a recipe listed under several providers; list unsupported rows last with no action; show "Untuned" only where `takes_recipes` is set. Tests in the picker's `recipes` module. Covers:
  - `model-picker / Recipe listed under two providers`, `Recipe listed under one provider`;
  - `model-picker / Row of an unsupported recipe`, `Enter on an unsupported recipe`;
  - `model-picker / File without a recipe` (updated), `File under another engine`.

  Verify with `GPUI -E 'test(/model_picker::.*recipes::/)'`.
- [x] 18.2 Implement the "Pinned provider" badge and the `TrustPin` state (design D12): Enter calls `querymt/recipes/trustProvider`, a required confirmation replaces the rows, "Trust and continue" calls again with `confirm = true`, and the row's action follows. Tests in the picker module (`recipe_pins`), with a stub agent that answers `trustProvider`. Covers `model-picker / Row of an untrusted pinned recipe`, `Pin trusted without a question`, `Pin needs confirmation`, `Pin confirmation declined`, `Pin confirmation accepted`, plus `pin_confirmation_with_the_keyboard` (arrows choose the button, "Cancel" by default; Enter activates it; DEV-23). Verify with `GPUI -E 'test(/recipe_pins::/)'`.
- [x] 18.3 Show the provider type and pin in the preview and the details, read `targets` instead of `model_id`, and make Enter on a preview with several targets save without picking. Tests in the picker modules `recipe_preview` and `recipe_details`. Covers `model-picker / Preview names the provider type`, `Preview of a recipe two providers run`, `Preview of a recipe no provider runs`, `Details of a pinned recipe`. Verify with `GPUI -E 'test(/recipe_preview::|recipe_details::/)'`.
- [x] 18.4 Update `crates/querymt-gpui/knowledge/ui.md` (rows per provider, the not-supported state, the `TrustPin` state, `takes_recipes`) and `knowledge/quick-panel.md` (the pin confirmation is available in the model sheet). Verify both pages name the new store fields and the picker state.
- [x] 18.5 Run `cargo fmt -p querymt-gpui -- --check`, `cargo cl-gpui` and `cargo check -p querymt-gpui --target wasm32-unknown-unknown`. Verify all three pass.

## 19. Integration checks for provider types and pinned builds

- [x] 19.1 Extend the `CHANGELOG.md` entries under "Unreleased": provider types (`<base>+<build>`), recipes listed per provider, pinned builds with `recipes/providers.toml`, `--trust-provider`, `querymt/recipes/trustProvider`, and the per-artifact signature policy in `querymt`. Verify the entry on sampling defaults now says "base `llama_cpp` or `mistralrs`".
- [x] 19.2 Build and test the downstream packages of `querymt` and of the agent crates: list them with `cargo tree -i querymt --workspace --depth 1`, then run `cargo t-agent --no-run`, `cargo check -p querymt-mobile-ffi`, and `cargo check -p querymt-py -p querymt-agent-py` with `PYO3_PYTHON` set to Python 3.10 or newer. Verify each succeeds.
- [x] 19.3 Run `scripts/generate-types.sh` and verify no checked-in generated file is left out of date.
- [x] 19.4 Mark DEV-3 and DEV-CLI-1 in `deviations.md` as superseded by groups 15 and 16 (they describe finding one llama.cpp provider), and record any new deviation of groups 13 to 18. Verify every entry has a status and a ruling.
- [ ] 19.5 By hand, with the agent, Desktop and `qmt` built from this change:
  - configure two llama.cpp providers under free names and confirm a catalog recipe is listed under both, and that `qmt -r <id>` asks for `--provider`;
  - save a recipe pinned to the digest of a published `ghcr.io/querymt/llama-cpp` artifact while no llama.cpp provider is configured, and confirm it loads without a question;
  - pin an artifact the host's signer did not sign, and confirm that the picker and `qmt` both ask, and that declining fetches nothing.

  Record the result in the pull request. This is a manual check because it pulls provider artifacts.
- [x] 19.6 Run `openspec validate add-model-recipes --strict` and verify it reports the change as valid.

## Workflow follow-up

- Decide whether the built-in catalog moves to its own repository; only the default URL changes.
- Plan the follow-ups named in proposal.md Non-goals: other bases such as vLLM, publishing patched llama.cpp builds and their recipes, recipes from mesh peers, workspace recipes, GGUF sampling metadata.
- Archive the change after review.
