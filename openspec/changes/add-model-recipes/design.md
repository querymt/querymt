# Design

## Context

See proposal.md - Why. The code this design builds on:

- **Two consumers that share no agent code.**
  - `qmt` (`crates/cli`) builds a provider directly: `crates/cli/src/main.rs` resolves provider and model, then calls `registry.builder(...)` with `-o` options. It has no sessions and does not depend on the agent crates.
  - QueryMT Desktop (`crates/querymt-gpui`) talks to an agent over ACP. It has no provider code and also builds for `wasm32-unknown-unknown`.
  - Both already depend on, or sit above, `querymt-provider-common`.
- **Model list.** `crates/agent-runtime/src/model_registry.rs` `ModelEntry` (`#[typeshare]`, snake_case) is what `querymt/models` returns. `fetch_cached_gguf_models` lists Hugging Face cache files for the `llama_cpp` and `mistralrs` factories. `crates/agent-runtime/src/model_inventory.rs` `ModelInventory` holds the snapshot and announces changes (`subscribe_updates`, then `control/notifications.rs` `announce_model_catalog_updates` sends `querymt/models/changed`).
- **Model selection.**
  - Clients send `session/set_config_option` with `configId = "model"` and the entry in `_meta.querymt.modelEntry` (`crates/agent-runtime/src/agent/handle/send_agent_config.rs` `select_session_model`).
  - `crates/agent-runtime/src/agent/session_actor.rs` `apply_model_selection` splits the id with `parse_transport_model_id`, returns early when `is_current_binding`, and takes parameters from `SessionProvider::selection_params` (`crates/agent-runtime/src/session/provider.rs`), which is empty for any model but the profile's.
  - `apply_model_binding` stores them with `create_or_get_llm_config` and writes a `SessionModelBinding` (`crates/agent-core/src/session_control.rs`). The binding has a `model_id` separate from `provider` and `model`.
  - `transition_model_with_config` already selects a model with explicit parameters.
- **What a session reports.** `crates/agent-runtime/src/agent/session_registry.rs` `model_config_option(provider, model, node)` rebuilds the id as `provider/model`. It is called from `handle/core.rs` `model_option_of` and from `session/config_projection.rs` on `AgentEventKind::ProviderChanged` (`crates/agent-protocol-types/src/events.rs`), which carries `provider` and `model` but not the binding's `model_id`.
- **Provider configuration.** `crates/agent-runtime/src/session/provider_config.rs` `resolve_provider_config` starts from the provider's static config, merges the session's parameters over it, then applies `ModelDefaults::for_model(provider_name, model, info)` (`crates/agent-services/src/model_heuristics.rs`). The name passed is the configured name, not the factory name; `binding.factory.name()` is available there.
- **Downloads.** `crates/provider-common/src/lib.rs` has `download_hf_file` (async), `download_hf_file_sync`, `DownloadProgress`, `ProgressCallback` and `terminal_progress`. `crates/provider-common/src/hf_gguf.rs` has `split_parts` and `HfModelFiles`. The llama.cpp provider downloads inside its constructor with `terminal_progress` (`crates/providers/llama-cpp/src/provider.rs`), so a client sees nothing while it runs.
- **Provider options.** `crates/providers/llama-cpp/src/config.rs` `LlamaCppConfig` (`deny_unknown_fields`). It is a plugin (extism or native library): the host cannot call into it for anything but the factory methods of `crates/querymt/src/plugin/mod.rs` `LLMProviderFactory`.
- **Remote data pattern.** `crates/querymt/src/providers/registry.rs` caches `models.dev.json` in the config directory and refreshes it after 24 hours (`update_providers_if_stale`). `crates/querymt-utils/src/providers.rs` `config_dir` resolves `~/.qmt`.
- **Picker.** `crates/querymt-gpui/src/ui/model_picker.rs` `ModelPicker` builds `sections` → `groups` → `rows`, keeps the highlight as a selection key, and emits `ModelPickerEvent::Picked`. `crates/querymt-gpui/src/store.rs` `Model` keeps the raw entry (`raw`), `parse_models` reads `querymt/models`, `supports_method` reads `querymt/capabilities`, and recents and per-mode picks resolve keys with `find_model_exact`.
- **club-3090.** One compose file per entry under `models/<model>/<engine>/compose/<topology>/<quant>/<serving>.yml`, a registry at `scripts/lib/profiles/registry.yaml`, model profiles with `weights:` (repository, files, size) and `sampler_profiles`.

## Goals / Non-Goals

**Goals:**
- One implementation of recipes, used by `qmt` and by the agent, so both read the same files and agree on what a recipe means.
- No change to the provider plugin contract and no session database migration.
- Recipes work through the existing model selection path, so recents, per-mode models, delegates and the quick panel need no recipe-specific code.

**Non-Goals:**
- Sharing recipe code with `querymt-gpui`. The app only reads what the agent sends.
- Verifying that a recipe's options are good. Validation checks shape and allowed keys; quality is the catalog's job.

## Decisions

### D1: A new crate `querymt-recipes` holds everything both consumers need
`crates/recipes` (package `querymt-recipes`), with these modules:
- `document`: the serde types, validation, effective options for a variant, digest.
- `allowed`: the allowed option table for `llama_cpp` (key, value type, nested keys of `speculative`).
- `reference`: parsing references, `qmt://recipe/` encoding, URL fetch with limits, GitHub file page rewrite.
- `store`: saved recipes in `<config_dir>/recipes`.
- `catalog`: the catalog document, `sources.toml`, cached copies, refresh, the embedded copy, `pack`.
- `files`: the list of Hugging Face files of a recipe, cache state, download.
- `machine`: RAM and GPU memory, fit.
- `resolve`: `RecipeSet` (saved plus catalogs), lookup by id, covering recipes and the default recipe of a file.

Dependencies:
- `querymt-provider-common` (path) for `HfFileRef`, cache listing and downloads.
- `querymt-utils` (path, feature `providers`) for `config_dir`.
- Crate-local: `reqwest` 0.13 (`default-features = false`, features `rustls`, as the other crates declare it), `sha2` 0.11, `toml` and `base64` from the workspace, `sysinfo` and `fs2` (both already in `Cargo.lock`), `serde`, `serde_json`, `thiserror`, `tokio` (for the async fetch and download).

The crate is never a normal or build dependency of a provider crate or of `querymt-gpui` (the one exception is the dev-dependency of `qmt-llama-cpp` for the D2 test, which is not linked into the plugin), so the `wasm32-wasip1` plugin builds and the `wasm32-unknown-unknown` app build are unaffected. It is added to the workspace `members` and `default-members`, and `cargo hakari generate` updates `querymt-workspace-hack`.

Alternatives:
- Put it in `querymt-provider-common`: that crate is linked into provider plugins, which need none of this.
- Put it in `querymt-agent-services`: `qmt` does not depend on the agent crates and should not start to.

### D2: The allowed options are a table in `querymt-recipes`, not the provider's schema
The provider's JSON Schema is only available after loading the plugin, and it lists every option, including the ones recipes must not set. So `allowed` is a hand-written table of key and type for the options in specs/model-recipes ("Sampling and reasoning options…", "Context and cache options…", "Load and speculative options…").

A test in `qmt-llama-cpp` (feature `native`) builds a `LlamaCppConfig` from a recipe that sets every allowed key, so a renamed or removed provider option fails that test instead of failing at a user's load.

Alternative: derive the table from `LlamaCppConfig` with an attribute. That couples the plugin crate to recipes and still needs the deny list.

### D3: Recipe files become provider options when the options are built
`document::effective_options(variant)` returns a JSON object: `[config]`, overlaid by the variant, plus:
- `model` = the canonical id of `model.ref` (`querymt_provider_common::canonical_id_from_hf`), the same string a cached entry uses;
- `mmproj_path` = `model.mmproj`;
- `shards` = `model.shards`;
- `speculative.model` = `model.draft`.

The provider already accepts Hugging Face references for all four, so no provider change is needed. `model.revision` is used by the download (D7); the provider finds the files in the cache.

### D4: A recipe is a model id, resolved when it is selected
```mermaid
sequenceDiagram
    participant C as Client (Desktop)
    participant A as Agent handle
    participant S as Session actor
    participant R as RecipeSet
    C->>A: session/set_config_option model = llama_cpp/recipe:x@instruct
    A->>S: SetSessionModel
    S->>R: resolve("x", "instruct")
    R-->>S: recipe, state, effective options
    alt state is not ready
        S-->>C: invalid params, error = recipe_not_downloaded
    else ready
        S->>S: transition with params (model = hf ref, custom = options)
        S-->>C: config options, model = llama_cpp/recipe:x@instruct
    end
```

- `apply_model_selection` checks the model part for the `recipe:` prefix before the `is_current_binding` shortcut. A recipe selection always resolves and goes through `apply_model_binding` with explicit parameters. `create_or_get_llm_config` deduplicates identical parameters, so re-selecting an unchanged recipe changes nothing, and re-selecting a changed one applies it (specs/model-recipe-sessions "Sessions keep the options they were given").
- The binding's `model_id` is the recipe model id; `provider` and `model` are the configured provider and the Hugging Face reference. The stored parameters are the effective options. Nothing recipe-specific is stored, so no migration.
- `model_config_option` takes the binding's `model_id` and uses it for the option's value and `modelEntry.id`. `AgentEventKind::ProviderChanged` gains `model_id: Option<String>` (`#[serde(default, skip_serializing_if = "Option::is_none")]`), so `config_projection` and replayed sessions report it. Old events without the field fall back to `provider/model`, as today.
- A cached file's id is redirected to its `default_recipe` in the same place, unless the pair is the profile's own model (`selection_params` already knows that case).
- The resolver for the model part is a small type in `querymt-agent-runtime` (`session/recipes.rs`) that owns an `Arc<RecipeSet>` and the configured provider name for the `llama_cpp` factory. It is injected into `SessionProvider` (an `ArcSwapOption` shared by the provider's clones, installed by `AgentConfigBuilder::new` and replaceable by tests through `set_recipes`), so the session actor reaches it through `self.config.provider`.

Alternatives:
- Keep the file's id as the model id and pass the recipe in `_meta`: two recipes for one file would be the same model to recents, per-mode picks and the current mark.
- Resolve at every provider build: a catalog refresh would change running sessions.

### D5: Variants are separate entries in the model list
`ModelInventory` adds one `ModelEntry` per recipe and one per variant (`recipe.variant` set). The app's recents and per-mode picks look keys up in the model list (`find_model_exact`), so a variant must be an entry to be remembered. The picker's "Recipes" group filters on `recipe.variant` being absent. The recipe's entry has the title as its `label`; a variant's entry has `<title> (<variant name>)`, so clients that show only labels can tell the entries apart. Desktop composes its rows from `recipe.title` and `recipe.variant.name`, not from the label.

### D6: Recipes join the model list in `enumerate_local_catalog`
`enumerate_local_catalog` asks the recipe resolver for entries after the provider entries are known, and sets `default_recipe` on cached entries. `ModelEntry` gains `recipe: Option<RecipeSummary>` and `default_recipe: Option<String>` (both `skip_serializing_if`). Besides the fields the spec names, `RecipeSummary` carries `model_repo` (the repository of `model.ref`), which the picker's search needs. Recipe entries are local only: `enumerate_remote_models` is unchanged, and what a node offers to peers (`provider_catalog`) keeps listing files, not recipes.

Reading saved recipes and cached catalogs is file I/O on each local refresh (`LOCAL_TTL` 300 s, or `querymt/refreshModels`). A stale catalog is fetched in a spawned task that calls `ModelInventory::invalidate_local` and a refresh when the content changed, which produces `querymt/models/changed`.

### D7: The agent downloads recipe files itself, before selection
The provider's constructor would download a missing file with no progress visible to a client and no way to cancel. So:
- `querymt-provider-common` gains `download_hf_files(files, revision, total_hint, progress) -> Result<Vec<PathBuf>>` (async, built on `download_hf_file` through the generic `download_files_with`), which reports one total over all files (`total_hint`, for example `model.size_bytes`, until every file has reported its size), and `cached_hf_file(repo, file) -> Option<PathBuf>`.
- `querymt-agent-runtime` gains a `RecipeDownloads` service (one per agent handle): at most one running download, held as a `tokio::task::JoinHandle` plus the latest progress. Cancel aborts the task. Progress is throttled to 4 per second and sent with `ClientNotifier::notify`, like `announce_model_catalog_updates`.
- On completion it invalidates the local model snapshot, so the entry turns `ready` and `querymt/models/changed` follows.
- Selecting a recipe that is not `ready` fails (specs/model-recipe-sessions "Selecting a recipe that cannot be used"). The provider therefore always finds the files cached.

`qmt` calls the same `download_hf_files` with a terminal progress callback built on `indicatif`, as `terminal_progress` does today, and stops on Ctrl+C by dropping the future (`tokio::select!` with `tokio::signal::ctrl_c`).

Alternatives:
- Route progress out of the plugin: needs a plugin contract change for both plugin kinds.
- One download per recipe in parallel: two recipes can share a file, and the cache's behaviour for two writers of one file is not something to rely on.

### D8: Machine memory is read by the host
`machine` reads total RAM with `sysinfo`. For GPUs:
- macOS on Apple silicon: one GPU, unified memory (specs/model-recipes "Fit on unified memory").
- Elsewhere: `nvidia-smi --query-gpu=memory.total --format=csv,noheader,nounits`, with a 2-second limit, read once per process. Without `nvidia-smi`, GPU memory is unknown and the fit is `unknown`.

The provider knows its devices (`crates/providers/llama-cpp/src/memory.rs` `query_gpu_memory`), but exposing that needs a new factory method in both plugin contracts. The seed catalog targets NVIDIA cards and Macs, which this covers. AMD and Intel GPUs get `unknown`, which hides nothing.

### D9: Catalogs follow the models.dev pattern, plus an embedded copy
- `recipes/catalog.json` in this repository is the built-in catalog. `querymt-recipes` embeds it with `include_str!`.
- Its default URL is `https://raw.githubusercontent.com/querymt/querymt/main/recipes/catalog.json`, overridable with `QMT_RECIPE_CATALOG_URL` for tests and mirrors.
- Cached copies are `<config_dir>/recipes/catalogs/<name>.json`, with the file's modification time as the fetch time. A fetched document is parsed before it replaces the copy.
- A catalog is plain JSON so anyone can host one (club-3090 could publish its own). `qmt recipes pack` builds it with the same validation the clients use.

Alternative: OCI artifacts with cosign, as provider plugins use. Recipes cannot run code and can only set allowed options, so the simpler transport is enough for now; signing can be added per source later without changing the document.

### D10: Seed catalog and converter
- `scripts/recipes/club3090.py <club-3090 checkout> --out recipes/club-3090 --report recipes/club-3090/REPORT.md` reads `scripts/lib/profiles/registry.yaml`, the model profiles and each entry's compose file.
- It maps llama-server flags with a fixed table (specs/model-recipe-catalogs "Converted options and files") and writes one TOML per entry. The compose `command:` uses `${VAR:-default}`; the converter takes the defaults.
- Recipe ids are the club-3090 slug without the engine prefix (`qwen38-27b-single-iq4xs`).
- A status note longer than the recipe limit of 300 characters per caveat is whitespace-normalised and cut at a word boundary, ending in `…`; the full note stays at the recipe's `source`.
- `recipes/NOTICE` credits club-3090 (Apache-2.0) and names the commit converted.
- `recipes/catalog.json` is built with `qmt recipes pack recipes/ -o recipes/catalog.json --name querymt`. A test in `querymt-recipes` runs the pack check on the repository's folder, so a recipe edited without rebuilding fails CI.

The converter is a maintenance script, run by hand when club-3090 changes; its output is reviewed like any other change. It is Python because club-3090's registry is YAML with Python loaders, and the script is not shipped.

### D11: `qmt` flow
```mermaid
flowchart TD
    A[qmt -r REF prompt] --> B[resolve reference]
    B --> C{saved or catalog, and ready?}
    C -- yes --> G[build provider: static config < recipe < flags]
    C -- no --> D[print summary]
    D --> E{terminal?}
    E -- no, no --yes --> X[fail: name --yes and qmt recipes pull]
    E -- yes or --yes --> F[save if new, download with progress]
    F --> G
    G --> H[run prompt or chat]
```
- `crates/cli/src/cli_args.rs`: `--recipe/-r`, `--variant`, `--no-recipe`, `--yes/-y` on `CliArgs`; `--yes` is global, so it also follows `qmt recipes add|pull`. `--recipe` together with `--no-recipe` is refused as contradictory. `Commands::Recipes { command: Option<RecipesCommands> }`.
- Every reference argument (`--recipe`, `qmt recipes show|add|pull`) goes through one resolver, so all of them accept a local recipe file.
- `crates/cli/src/recipes/` (new module): the subcommands and the shared "summary, question, save, download" step.
- In `main.rs`, after `resolve_provider_and_model`, a recipe (explicit or matched) contributes `builder.parameter(k, v)` calls before the explicit flags and `-o` values, so later calls win.
- The provider name for a recipe is the first configured provider whose factory is `llama_cpp` (`PluginRegistry`), as in the agent. The factory is read from `providers.toml` (`factory`, else the name) and from factories already loaded; providers whose factory is still unknown are loaded through `PluginRegistry::get` only when no llama.cpp provider was found that way, so a normal run loads no extra plugin.

### D12: Desktop: recipe state lives in the store, the picker stays one entity
- `src/store.rs` (`src/store/recipes.rs`): `Model::recipe()` (a `RecipeInfo`) and `Model::default_recipe()` read `raw` on demand, so the many literal `Model` constructions stay unchanged. Per agent, the store keeps the recipe downloads (id → progress, from `querymt/recipes/downloadProgress`) and one pending pick `{ target, key }`, reset on connect and disconnect. On `completed` it applies the pick through the same calls `ModelPicker::pick` leads to (`set_session_option`, `choose_launch_model`, or `set_delegate_route` for a delegate's route, which the picker's `Target::Launch` carries as `delegate`), unless the target's model changed since (compared by selection key).
- Sizes are binary units rounded up to one decimal, without a trailing `.0` (15,408,000,000 bytes read "14.4 GB"); free space is rounded down.
- `src/ui/model_picker.rs`:
  - `sections` adds `Kind::Recipes` and drops cached models whose `default_recipe` is listed.
  - `model_row` draws the recipe parts (state text, progress bar, status badge) from existing kit pieces (`kit::badged`, the usage meter's bar).
  - A `Preview` state replaces the rows while the query is a reference: debounced 300 ms, one `querymt/recipes/preview` request at a time, a newer query drops the older answer.
  - A `Details` state replaces the rows for one recipe (`PickerFrame::Card` only).
  - The highlight key, the smooth scroll and the sticky heading are reused unchanged.
- Everything recipe-related is behind `supports_method("querymt/recipes/preview")`.
- Keys are handled by the picker's search wrapper, not `src/ui/keys.rs`: Cmd/Ctrl+Backspace is the search field's own `DeleteToBeginningOfLine` / `DeleteToPreviousWordStart` action, captured to cancel the highlighted download (else the field edits as before); Cmd/Ctrl+I (details) is a `capture_key_down`. A `keys.rs` binding of the same chord would lose to the field's deeper `Input` context, or, bound in that context, replace line deletion in every input.

The keyboard path, per the design guides: open picker → type or paste → arrows → Enter (use, download, or add) → Cmd/Ctrl+I for details → Escape back → Escape closes. Every state has words, not colour alone: size, percentage, "Download failed", "Experimental".

### D13: Sampling defaults use the factory name
`ModelDefaults::for_model` gains a `factory: &str` argument. For `llama_cpp` and `mistralrs` it returns no temperature, top-p or top-k; `max_tokens` and provider options are unchanged. `resolve_provider_config` passes `binding.factory.name()`. The tests in `model_heuristics.rs` are updated, and two are added for the local factories.

## Risks / Trade-offs

- **[Risk] A recipe can make the user download many gigabytes from any Hugging Face repository.**
  - Mitigation: nothing downloads without an explicit action that names the size and repository (specs/model-recipe-cli "One question before saving or downloading", specs/model-picker "Enter on a recipe row"). The agent never downloads on selection.
- **[Risk] A catalog host is compromised and serves recipes with harmful settings.**
  - Recipes cannot set prompts, paths, URLs or credentials, and file references are Hugging Face only. The worst case is a bad-quality setup or a large download the user must still confirm.
  - Sessions keep the options they were given (D4), so a changed catalog does not alter running sessions.
- **[Risk] The picked cached file silently becomes a recipe (breaking).** A user who tuned nothing gets different, better-founded settings; a user with a profile for that model keeps the profile's parameters. `--no-recipe` covers `qmt`. Desktop has no switch to run a covered file bare; removing or not having the recipe is the way. Recorded in `CHANGELOG.md`.
- **[Risk] club-3090 recipes are tuned for 24 GB NVIDIA cards.**
  - On Macs they are judged by the unified-memory rule and may be listed although untested there. Their `source` and measured hardware are shown.
  - Mac-specific recipes can be added to `recipes/` by hand next to the converted ones.
- **[Risk] Converted recipes may not behave as on llama-server.** The provider is in-process and builds its own prompt and sampling chain. Entries with a patched chat template are marked experimental (specs/model-recipe-catalogs "Entries that cannot be converted faithfully"). The first conversion is smoke-tested on real hardware before it is published (tasks, group 9).
- **[Risk] The default catalog URL points at this repository's `main` branch.** A push to `main` publishes to every client within a day. The pack check in CI and review are the gate. Moving to a dedicated repository later changes only the default URL.
- **[Trade-off] One download at a time.** Simple to reason about and to cancel; a second recipe has to wait.
- **[Trade-off] GPU memory through `nvidia-smi`.** No plugin contract change, but no figures for AMD or Intel GPUs.
- **[Risk] `sysinfo` and `fs2` behave differently per platform.** Both are only used for a fit hint and a free-space check; a failed read gives `unknown` or skips the check, never an error. Linux and Windows paths are not verified on the macOS development machine; CI covers Linux.

## Migration Plan

- No stored data changes. Existing sessions keep their model ids and parameters.
- Old agent, new Desktop: no recipe methods advertised, so the picker behaves as before.
- New agent, old Desktop: recipe entries appear as ordinary models under their provider; picking a ready one works, picking a missing one shows the agent's error text.
- Rollback: revert the packages. Files under `~/.qmt/recipes` are ignored by older versions. Sessions bound to a recipe keep working, because their stored parameters are plain provider options.

## Open Questions

- Should the built-in catalog move to its own repository (`querymt/recipes`) so community recipes do not need a pull request against the main repository? It changes the default URL only.
- Should Desktop get a settings page for catalog sources? `qmt recipes sources` covers it until then.
