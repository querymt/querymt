# Design

## Context

See proposal.md - Why. The code this design builds on:

- **Two consumers that share no agent code.**
  - `qmt` (`crates/cli`) builds a provider directly: `crates/cli/src/main.rs` resolves provider and model, then calls `registry.builder(...)` with `-o` options. It has no sessions and does not depend on the agent crates.
  - QueryMT Desktop (`crates/querymt-gpui`) talks to an agent over ACP. It has no provider code and also builds for `wasm32-unknown-unknown`.
  - Both already depend on, or sit above, `querymt-provider-common`.
- **Model list.** `crates/agent-protocol-types/src/models.rs` `ModelEntry` (`#[typeshare]`, snake_case) is what `querymt/models` returns. `fetch_cached_gguf_models` lists Hugging Face cache files for the `llama_cpp` and `mistralrs` factories. `crates/agent-providers/src/model_inventory.rs` `ModelInventory` holds the snapshot and announces changes (`subscribe_updates`, then `control/notifications.rs` `announce_model_catalog_updates` sends `querymt/models/changed`).
- **Model selection.**
  - Clients send `session/set_config_option` with `configId = "model"` and the entry in `_meta.querymt.modelEntry` (`crates/agent-kernel/src/agent/handle/send_agent_config.rs` `select_session_model`).
  - `crates/agent-kernel/src/agent/session_actor.rs` `apply_model_selection` splits the id with `parse_transport_model_id`, returns early when `is_current_binding`, and takes parameters from `SessionProvider::selection_params` (`crates/agent-kernel/src/session/provider.rs`), which is empty for any model but the profile's.
  - `apply_model_binding` stores them with `create_or_get_llm_config` and writes a `SessionModelBinding` (`crates/agent-core/src/session_control.rs`). The binding has a `model_id` separate from `provider` and `model`.
  - `transition_model_with_config` already selects a model with explicit parameters.
- **What a session reports.** `crates/agent-kernel/src/agent/session_registry.rs` `model_config_option(provider, model, node)` rebuilds the id as `provider/model`. It is called from `handle/core.rs` `model_option_of` and from `session/config_projection.rs` on `AgentEventKind::ProviderChanged` (`crates/agent-protocol-types/src/events.rs`), which carries `provider` and `model` but not the binding's `model_id`.
- **Provider configuration.** `crates/agent-kernel/src/session/provider_config.rs` `resolve_provider_config` starts from the provider's static config, merges the session's parameters over it, then applies `ModelDefaults::for_model(provider_name, model, info)` (`crates/agent-services/src/model_heuristics.rs`). The name passed is the configured name, not the factory name; `binding.factory.name()` is available there.
- **Downloads.** `crates/provider-common/src/lib.rs` has `download_hf_file` (async), `download_hf_file_sync`, `DownloadProgress`, `ProgressCallback` and `terminal_progress`. `crates/provider-common/src/hf_gguf.rs` has `split_parts` and `HfModelFiles`. The llama.cpp provider downloads inside its constructor with `terminal_progress` (`crates/providers/llama-cpp/src/provider.rs`), so a client sees nothing while it runs.
- **Provider options.** `crates/providers/llama-cpp/src/config.rs` `LlamaCppConfig` (`deny_unknown_fields`). It is a plugin (extism or native library): the host cannot call into it for anything but the factory methods of `crates/querymt/src/plugin/mod.rs` `LLMProviderFactory`.
- **Remote data pattern.** `crates/querymt/src/providers/registry.rs` caches `models.dev.json` in the config directory and refreshes it after 24 hours (`update_providers_if_stale`). `crates/querymt-utils/src/providers.rs` `config_dir` resolves `~/.qmt`.
- **Picker.** `crates/querymt-gpui/src/ui/model_picker.rs` `ModelPicker` builds `sections` → `groups` → `rows`, keeps the highlight as a selection key, and emits `ModelPickerEvent::Picked`. `crates/querymt-gpui/src/store.rs` `Model` keeps the raw entry (`raw`), `parse_models` reads `querymt/models`, `supports_method` reads `querymt/capabilities`, and recents and per-mode picks resolve keys with `find_model_exact`.
- **club-3090.** One compose file per entry under `models/<model>/<engine>/compose/<topology>/<quant>/<serving>.yml`, a registry at `scripts/lib/profiles/registry.yaml`, model profiles with `weights:` (repository, files, size) and `sampler_profiles`.
- **Provider type.**
  - A plugin reports its own name: `crates/querymt/src/plugin/host/native.rs` `NativeFactoryProxy::name` returns the `name` of `native_abi::Describe`. `crates/providers/llama-cpp/src/lib.rs` returns the literal `llama_cpp`.
  - The name a provider has in `providers.toml` is free text; two providers can run the same plugin type.
  - Code that depends on the type compares literals: `crates/agent-providers/src/model_registry.rs` `fetch_cached_gguf_models` and `crates/agent-services/src/model_heuristics.rs` (`llama_cpp` or `mistralrs`).
- **Plugin artifacts.**
  - `crates/querymt/src/plugin/host/oci.rs` `pull_and_extract` verifies every OCI pull for one signer repository (`trusted_github_repository`), or for none when verification is turned off for the whole host. It records the digest the reference resolved to.
  - `crates/querymt/src/plugin/host/mod.rs` checks a `ProviderConfig` with `locked` against its `@sha256:` digest, `kind` and `features`. `PluginRegistry` takes providers from its config and from `register_static` only.
  - Profiles pin providers with `ProfileProviderRequirement` (`crates/agent/src/profile_host.rs`) and get them through a registry of their own (`crates/agent/src/profiles.rs`).

## Goals / Non-Goals

**Goals:**
- One implementation of recipes, used by `qmt` and by the agent, so both read the same files and agree on what a recipe means.
- No change to the provider plugin contract and no session database migration.
- Recipes work through the existing model selection path, so recents, per-mode models, delegates and the quick panel need no recipe-specific code.
- A provider's configured name never decides anything. Recipes are matched by the type a plugin reports, and a patched build is a type of its own.
- A recipe can bring the build it needs, and no build is loaded without the user's trust.

**Non-Goals:**
- Sharing recipe code with `querymt-gpui`. The app only reads what the agent sends.
- Verifying that a recipe's options are good. Validation checks shape and allowed keys; quality is the catalog's job.

## Decisions

### D1: A new crate `querymt-recipes` holds everything both consumers need
`crates/recipes` (package `querymt-recipes`), with these modules:
- `document`: the serde types, validation, effective options for a variant, digest.
- `allowed`: the allowed option table per base, for `llama_cpp` only (key, value type, nested keys of `speculative`), and the keys no recipe may set.
- `provider`: which providers run a recipe, the support check against a provider's option schema, and the trusted pins file (D14, D15).
- `reference`: parsing references, `qmt://recipe/` encoding, URL fetch with limits, GitHub file page rewrite.
- `store`: saved recipes in `<config_dir>/recipes`.
- `catalog`: the catalog document, `sources.toml`, cached copies, refresh, the embedded copy, `pack`.
- `files`: the list of Hugging Face files of a recipe, cache state, download.
- `machine`: RAM and GPU memory, fit.
- `resolve`: `RecipeSet` (saved plus catalogs), lookup by id, covering recipes and the default recipe of a file under a provider.

Dependencies:
- `querymt-provider-common` (path) for `HfFileRef`, cache listing and downloads.
- `querymt-utils` (path, feature `providers`) for `config_dir`.
- `querymt` (path, `default-features = false`, feature `plugin_host`) for the pinned reference check it shares with profiles (D15). Both consumers already depend on `querymt` with more features.
- Crate-local: `reqwest` 0.13 (`default-features = false`, features `rustls`, as the other crates declare it), `sha2` 0.11, `toml` and `base64` from the workspace, `sysinfo`, `fs2` and `jsonschema` (all already in `Cargo.lock`; `jsonschema` with `default-features = false`; the workspace enables its retrieving features for other crates, so the support check builds its validator with a retriever that refuses every external reference), `serde`, `serde_json`, `thiserror`, `tokio` (for the async fetch and download).

The crate is never a normal or build dependency of a provider crate or of `querymt-gpui` (the one exception is the dev-dependency of `qmt-llama-cpp` for the D2 test, which is not linked into the plugin), so the `wasm32-wasip1` plugin builds and the `wasm32-unknown-unknown` app build are unaffected. It is added to the workspace `members` and `default-members`, and `cargo hakari generate` updates `querymt-workspace-hack`.

Alternatives:
- Put it in `querymt-provider-common`: that crate is linked into provider plugins, which need none of this.
- Put it in `querymt-agent-services`: `qmt` does not depend on the agent crates and should not start to.

### D2: Allowed options are a host table per base; a build's own options are checked against its schema
Two checks, at two times:
- **When a recipe is read.** `allowed` holds, per base, a hand-written table of key and type for the options in specs/model-recipes ("Sampling and reasoning options…", "Context and cache options…", "Load and speculative options…"), and the list of keys no recipe may set.
  - A recipe for a base may set only table keys.
  - A recipe for a build (`<base>+<build>`) may also set keys outside the table, because the host cannot know a patched build's options. The refused keys stay refused.
  - No plugin is loaded for this check.
- **When a recipe meets a provider.** `provider::support` validates the effective options of the recipe, and of each variant, against that provider's JSON Schema (`LLMProviderFactory::config_schema`), by name and by value, and names the first option that fails. This is what marks a recipe not supported on a build that lacks an option or an enum value (specs/model-recipes "Whether a provider's build supports a recipe"). It runs where the factory is already loaded: in the agent's model enumeration, and in `qmt` once the provider is chosen.

The provider's schema alone cannot do the first check: it is only available after loading the plugin, and it lists every option, including the ones recipes must not set.

A test in `qmt-llama-cpp` (feature `native`) builds a `LlamaCppConfig` from a recipe that sets every allowed key, and checks that this recipe is supported against the provider's own schema. A renamed or removed provider option fails that test instead of failing at a user's load.

Alternatives:
- Derive the table from `LlamaCppConfig` with an attribute: couples the plugin crate to recipes and still needs the refused list.
- The host table only, for builds too: a patched build's new option could not be used until a QueryMT release names it.

### D3: Recipe files become provider options when the options are built
`document::effective_options(variant)` returns a JSON object: `[config]`, overlaid by the variant, plus:
- `model` = the canonical id of `model.ref` (`querymt_provider_common::canonical_id_from_hf`), the same string a cached entry uses;
- `mmproj_path` = `model.mmproj`;
- `shards` = `model.shards`;
- `speculative.model` = `model.draft`.

The provider already accepts Hugging Face references for all four, so no provider change is needed. `model.revision` is used by the download (D7); the provider finds the files in the cache.

This mapping belongs to the base `llama_cpp` and applies to its builds unchanged. Another base would bring its own file roles and mapping (proposal.md Non-goals).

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
    R-->>S: recipe, provider match, support, pin trust, state, effective options
    alt provider does not run it, build does not support it, or pin not trusted
        S-->>C: invalid params with the reason
    else state is not ready
        S-->>C: invalid params, error = recipe_not_downloaded
    else ready
        S->>S: transition with params (model = hf ref, custom = options)
        S-->>C: config options, model = llama_cpp/recipe:x@instruct
    end
```

- `apply_model_selection` checks the model part for the `recipe:` prefix before the `is_current_binding` shortcut. A recipe selection always resolves and goes through `apply_model_binding` with explicit parameters. `create_or_get_llm_config` deduplicates identical parameters, so re-selecting an unchanged recipe changes nothing, and re-selecting a changed one applies it (specs/model-recipe-sessions "Sessions keep the options they were given").
- The binding's `model_id` is the recipe model id; `provider` and `model` are the provider named in the id (configured, or host-added, D15) and the Hugging Face reference. The stored parameters are the effective options. Nothing recipe-specific is stored, so no migration.
- `model_config_option` takes the binding's `model_id` and uses it for the option's value and `modelEntry.id`. `AgentEventKind::ProviderChanged` gains `model_id: Option<String>` (`#[serde(default, skip_serializing_if = "Option::is_none")]`), so `config_projection` and replayed sessions report it. Old events without the field fall back to `provider/model`, as today.
- A cached file's id is redirected to its `default_recipe` in the same place, unless the pair is the profile's own model (`selection_params` already knows that case).
- The resolver for the model part is a small type in `querymt-agent-runtime` (`session/recipes.rs`) that owns an `Arc<RecipeSet>` and, for every provider, its type and option schema (D14). It is injected into `SessionProvider` (an `ArcSwapOption` shared by the provider's clones, installed by `AgentConfigBuilder::new` and replaceable by tests through `set_recipes`), so the session actor reaches it through `self.config.provider`.

Alternatives:
- Keep the file's id as the model id and pass the recipe in `_meta`: two recipes for one file would be the same model to recents, per-mode picks and the current mark.
- Resolve at every provider build: a catalog refresh would change running sessions.

### D5: Variants are separate entries in the model list
`ModelInventory` adds one `ModelEntry` per recipe and one per variant (`recipe.variant` set). The app's recents and per-mode picks look keys up in the model list (`find_model_exact`), so a variant must be an entry to be remembered. The picker shows one row per recipe, provider and node, standing for one of these entries, with a button for each. The recipe's entry has the title as its `label`; a variant's entry has `<title> (<variant name>)`, so clients that show only labels can tell the entries apart. Desktop composes its rows from `recipe.title` and `recipe.variant.name`, not from the label.

### D6: Recipes join the model list in `enumerate_local_catalog`
`enumerate_local_catalog` asks the recipe resolver for entries after the provider entries are known, and sets `default_recipe` on cached entries. A recipe gets one entry per provider that runs it (D14). `ModelEntry` gains `recipe: Option<RecipeSummary>`, `default_recipe: Option<String>` and `takes_recipes: bool` (all `skip_serializing_if`). `RecipeSummary` carries `provider_type`, `support`, `support_reason` and, on a host-added provider, `pin`. Besides the fields the spec names, `RecipeSummary` carries `model_repo` (the repository of `model.ref`), which the picker's search needs. Recipe entries are local only: `enumerate_remote_models` is unchanged, and what a node offers to peers (`provider_catalog`) keeps listing files, not recipes.

With a recipe service, cached GGUF files are listed from the service's cache root (the Hugging Face cache, `hf_cache_root()`), the root the recipe states are computed from, so a listed file and the recipe covering it read one cache (tests pass a temporary one).

Reading saved recipes and cached catalogs is file I/O on each local refresh (`LOCAL_TTL` 300 s, or `querymt/refreshModels`). A stale catalog is fetched in a spawned task that calls `ModelInventory::invalidate_local` and a refresh when the content changed, which produces `querymt/models/changed`.

### D7: The agent downloads recipe files itself, before selection
The provider's constructor would download a missing file with no progress visible to a client and no way to cancel. So:
- `querymt-provider-common` gains `download_hf_files(files, revision, total_hint, progress) -> Result<Vec<PathBuf>>` (async, built on `download_hf_file` through the generic `download_files_with`), which reports one total over all files (`total_hint`, for example `model.size_bytes`, until every file has reported its size), and `cached_hf_file(repo, file) -> Option<PathBuf>`.
- `querymt-agent-providers` gains a `RecipeDownloads` service (one per agent handle): at most one running download, held as a `tokio::task::JoinHandle` plus the latest progress. Cancel aborts the task. Progress is throttled to 4 per second and sent with `ClientNotifier::notify`, like `announce_model_catalog_updates`.
- On completion it invalidates the local model snapshot, so the entry turns `ready` and `querymt/models/changed` follows.
- Selecting a recipe that is not `ready` fails (specs/model-recipe-sessions "Selecting a recipe that cannot be used"). The provider therefore always finds the files cached.
- For a recipe on a host-added provider, the service first has the registry fetch the pinned artifact (D15), reporting `phase = "provider"`, then loads it once to compare its reported type with the recipe's and to read its option schema. Only then are the files downloaded.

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

Alternative: OCI artifacts with cosign, as provider plugins use. A recipe without a pin cannot run code and can only set allowed options. A pinned build is trusted per artifact (D15), whichever catalog names it. So the simpler transport is enough for now; signing can be added per source later without changing the document.

### D10: Seed catalog and converter
- `scripts/recipes/club3090.py <club-3090 checkout> --out recipes/club-3090 --report recipes/club-3090/REPORT.md` reads `scripts/lib/profiles/registry.yaml`, the model profiles and each entry's compose file.
- It maps llama-server flags with a fixed table (specs/model-recipe-catalogs "Converted options and files") and writes one TOML per entry. The compose `command:` uses `${VAR:-default}`; the converter takes the defaults.
- Recipe ids are the club-3090 slug without the engine prefix (`qwen38-27b-single-iq4xs`).
- Every converted recipe gets `[provider]` with `factory = "llama_cpp"` and no pin: only mainline llama.cpp entries are converted.
- A status note longer than the recipe limit of 300 characters per caveat is whitespace-normalised and cut at a word boundary, ending in `…`; the full note stays at the recipe's `source`.
- `recipes/NOTICE` credits club-3090 (Apache-2.0) and names the commit converted.
- `recipes/catalog.json` is built with `qmt recipes pack recipes/ -o recipes/catalog.json --name querymt`. A test in `querymt-recipes` runs the pack check on the repository's folder, so a recipe edited without rebuilding fails CI.

The converter is a maintenance script, run by hand when club-3090 changes; its output is reviewed like any other change. It is Python because club-3090's registry is YAML with Python loaders, and the script is not shipped.

### D11: `qmt` flow
```mermaid
flowchart TD
    A[qmt -r REF prompt] --> B[resolve reference]
    B --> P{providers that run it}
    P -- none, no pin --> X1[fail: name the provider type]
    P -->|several, and no provider flag| X2[fail: list them, name --provider]
    P -->|one, or the provider flag| S{build supports it?}
    P -- none, has a pin --> T{pin trusted, or signed by the host's signer?}
    T -- yes --> C
    T -- no --> Q[show artifact, digest, signature result]
    Q -->|no terminal, and no trust flag| X3[fail: name --trust-provider and the digest]
    Q -- declined --> X5[fail: nothing fetched or recorded]
    Q -- confirmed --> C
    S -- no --> X4[fail: name the option]
    S -- yes --> C{saved or catalog, and ready?}
    C -- yes --> G[build provider: static config < recipe < flags]
    C -- no --> D[print summary]
    D --> E{terminal?}
    E -- no, no --yes --> X[fail: name --yes and qmt recipes pull]
    E -- yes or --yes --> F[save if new, download with progress]
    F --> G
    G --> H[run prompt or chat]
```
- `crates/cli/src/cli_args.rs`: `--recipe/-r`, `--variant`, `--no-recipe`, `--trust-provider`, `--yes/-y` on `CliArgs`; `--yes` is global, so it also follows `qmt recipes add|pull`. `--recipe` together with `--no-recipe` is refused as contradictory. `Commands::Recipes { command: Option<RecipesCommands> }`.
- Every reference argument (`--recipe`, `qmt recipes show|add|pull`) goes through one resolver, so all of them accept a local recipe file.
- `crates/cli/src/recipes/` (new module): the subcommands and the shared "summary, question, save, download" step.
- In `main.rs`, after `resolve_provider_and_model`, a recipe (explicit or matched) contributes `builder.parameter(k, v)` calls before the explicit flags and `-o` values, so later calls win.
- The provider is chosen by type (D14), never by name.
  - With `--provider`, only that provider is loaded, and its reported type is checked against the recipe.
  - Without it, a provider's type is taken from the `factory` key of `providers.toml` when present and from factories already loaded. Providers whose type is still unknown are loaded through `PluginRegistry::get` to ask them. A user with several providers avoids those loads by passing `--provider` or by setting `factory`.
  - `qmt recipes pull` decides whether a pinned recipe needs its pin the same way (the `factory` key first, then loading the providers without it), so it never proposes a pin a configured build makes unnecessary. `qmt recipes show` loads each configured provider to report its type and whether its build supports the recipe; a provider that cannot be loaded is left out. `qmt recipes list` loads no plugin and shows the recipe's type only.
  - The literal comparisons with `llama_cpp` go: `crates/cli/src/recipes/plan.rs` `llama_provider` and the provider-name check in `crates/cli/src/main.rs`.
- The pin question is separate from the save-and-download question, because `--yes` must not cover it. `--trust-provider sha256:<digest>` answers it for one digest. A host-added provider is added to the registry `qmt` built from `providers.toml` (D15).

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
- Provider facts (`store/recipes.rs` `RecipeInfo`): `provider_type`, `support` with its reason, and `pin`. Rows are keyed by model id, which already contains the provider, so one recipe under two providers is two rows with no new key. A row shows the provider name only when the recipe has more than one row.
- A `TrustPin` state replaces the rows, as `Preview` and `Details` do, in both picker frames. Enter on an untrusted pinned row calls `querymt/recipes/trustProvider` without `confirm`. Success continues with the row's action. `provider_confirmation_required` opens the state with the error's data, and "Trust and continue" calls again with `confirm = true`.
  - Keyboard: Up and Down switch between "Trust and continue" and "Cancel"; "Cancel" is chosen when the state opens, so an Enter meant for the row never trusts. The chosen button has the accent border, the action line names it, and Enter activates it. Escape cancels.
  - Any other error from `trustProvider` opens the state with the agent's message and "Cancel" only.
  - The action line of an untrusted pinned row reads "Trust provider, then <action>".
  - A preview whose only target is `unsupported` reads "Add" and Enter only saves, as with several targets, since an unsupported row has no action.
- The "Untuned" mark reads `takes_recipes` from the cached entry instead of assuming every cached GGUF row belongs to llama.cpp.
- Keys are handled by the picker's search wrapper, not `src/ui/keys.rs`: Cmd/Ctrl+Backspace is the search field's own `DeleteToBeginningOfLine` / `DeleteToPreviousWordStart` action, captured to cancel the highlighted download (else the field edits as before); Cmd/Ctrl+I (details) is a `capture_key_down`. A `keys.rs` binding of the same chord would lose to the field's deeper `Input` context, or, bound in that context, replace line deletion in every input.

The keyboard path, per the design guides: open picker → type or paste → arrows → Enter (use, download, or add) → Cmd/Ctrl+I for details → Escape back → Escape closes. Every state has words, not colour alone: size, percentage, "Download failed", "Experimental".

### D13: Sampling defaults use the factory name
`ModelDefaults::for_model` gains a `factory: &str` argument, the provider's type. For a type whose base is `llama_cpp` or `mistralrs` (D14) it returns no temperature, top-p or top-k; `max_tokens` and provider options are unchanged. `resolve_provider_config` passes `binding.factory.name()`. The tests in `model_heuristics.rs` are updated, and two are added for the local factories.

### D14: A provider is known by the type its plugin reports
- **Type.** `<base>` or `<base>+<build>`, split by one helper in `querymt-utils` (base, build, the character rules of specs/model-recipes "Recipe provider type"). `querymt-recipes` already depends on that crate; the agent crates and `qmt` gain the dependency where it is missing.
- **Naming a build.** A patched llama.cpp build changes the literal its factory returns from `name()` (`crates/providers/llama-cpp/src/lib.rs`), for example to `llama_cpp+club3090`. The plugin contract is unchanged: the name is what `Describe` already carries.
- **Base behaviour.** Code that compared the type with a literal compares the base instead: `fetch_cached_gguf_models` (cached GGUF rows), `ModelDefaults::for_model` (D13), the file roles and option mapping (D3) and the allowed table (D2).
- **Matching.** `provider::runs(recipe_type, provider_type)` holds when the types are equal, or when the recipe names a base and the provider's base equals it. Neither the configured name nor a pin is read.
- **Where types come from.**
  - Agent: `enumerate_local_catalog` already holds the loaded factory of every provider. The resolver keeps a map from provider name to type and option schema, built from `factory.name()` and `factory.config_schema()`. This replaces `llama_provider_name` and `LLAMA_FACTORY` in `session/recipes.rs`, which picked one provider.
  - `qmt`: D11.
- **Listing.** One entry per recipe and provider that runs it. `RecipeSet::covering` and the default recipe take the provider's type and schema, so a cached file under a `mistralrs` provider is never covered, and a build recipe wins on its build.

```mermaid
flowchart LR
    R1[recipe for llama_cpp] --> P1[provider reporting llama_cpp]
    R1 --> P2[provider reporting llama_cpp+club3090]
    R2[recipe for llama_cpp+club3090] --> P2
    R2 -. no such provider, recipe has a pin .-> H[host-added provider, D15]
```

Alternatives:
- Identify a build by its artifact digest: every rebuild changes it, and each feature build (CUDA, Metal, Vulkan) has its own, so a recipe would match one binary on one platform.
- A build field in `Describe`: a plugin contract change for both plugin kinds.
- An OCI annotation: absent for a provider loaded from a local file.
- A plain new name (`llama_cpp_club3090`): the host could not tell it is llama.cpp, so the build would lose cached GGUF rows, the sampling rule and every base recipe.

### D15: A pinned artifact becomes a host-added provider
```mermaid
flowchart TD
    A[recipe has a pin, no configured provider runs it] --> B{digest in recipes/providers.toml?}
    B -- yes --> L[registered as a provider]
    B -- no --> C[check the signature, fetch nothing]
    C -- verifies for the host's signer --> W1[record trust = host-signer]
    C -- anything else --> Q[show artifact, digest, signer, result]
    Q -- user confirms --> W2[record trust = signer or digest]
    Q -- user declines --> N[nothing fetched, nothing recorded]
    W1 --> L
    W2 --> L
    L --> F[fetch on download, load, compare the reported type]
```
- **Loader** (`querymt`, `crates/querymt/src/plugin/host/oci.rs`).
  - `pull_and_extract` takes a signature policy per pull: the host's signer (the default; every existing caller is unchanged), a named signer repository, or digest only.
  - `ProviderConfig` carries the policy in a field that is not read from `providers.toml`, so no user configuration can weaken verification. The policy types (`SignaturePolicy`, `SignatureCheck`) live in `plugin::host::config` next to `ProviderConfig`, which exists without the OCI loader.
  - A pull under a named signer verifies the signature at every load: the cached artifact stands in only after the signature verified (so the registry must be reachable). The registry loads every added provider whose policy is not digest-only the same way, so a `host-signer` pin is verified at load too; configured plugins keep their cache behaviour.
  - A new signature check verifies a reference for a signer without fetching the artifact. It answers verified, not verified, or unchecked (registry unreachable).
- **Registry** (`crates/querymt/src/plugin/host/mod.rs`).
  - `PluginRegistry` accepts and removes providers at run time. They are held apart from `config.providers`, so `provider_static_config_json` and a profile's provider lock (built from `config.providers` in `crates/agent/src/profiles.rs`) are unchanged.
  - They are added with `locked = true`, so the registry's existing digest, `kind` and `features` checks apply. A name that is configured, already added or held by a statically registered factory is refused; a provider removed while it loads is not registered.
  - `list_provider_names` keeps listing configured providers (profile checks mean those). `list_added_provider_names` lists the added ones and `all_provider_names` both.
  - The `oci://…@sha256:<64 hex>` reference check moves from `crates/agent/src/profiles.rs` next to `ProviderConfig`; profiles and recipes share it.
  - `register_static` and `register_static_as` replace a factory of the same name, including an added provider's; embedding code registers its static factories before providers are added. `register_static_as` (a factory under a chosen name) lets tests stand a fake factory where `get` resolves a host-added name.
- **Pins file** (`querymt-recipes`, `provider`). `recipes/providers.toml` records each trusted artifact and how it is verified at load (`trust`). The agent registers every entry at start-up and on `querymt/refreshModels`, under the name `<type>-<first 12 hex digits>`. `qmt` registers the one it needs. The agent serialises its own writes, reads the file again just before adding an entry and writes it atomically; there is no lock across processes (Risks). Reading the file is serialised too, so an older read never replaces a newer one. An entry whose verification changed (for example edited from `digest` to `signer`) is registered again, dropping any factory loaded under the old policy.
- **When an artifact is loaded.** Registering fetches and loads nothing. The artifact is fetched and loaded by a recipe's download (`phase = "provider"`) and by a selection when it is already cached; a listing never loads it, because loading a `signer` or `host-signer` entry verifies the signature over the network. Until it is loaded once in the process, a host-added entry has `support = "unknown"`. Selecting a trusted pin whose artifact is not on the machine fails with `recipe_not_downloaded` and fetches nothing.
- **Type check.** After the first load, `factory.name()` must equal the entry's `factory`. If not, the provider is removed from the registry and the mismatch is reported. The trust entry stays, so the user sees why.
- **Listing.** A recipe is listed under a host-added provider only while no configured provider runs it (D14). The provider itself stays registered while trusted, because sessions refer to it.
- **Sessions.** A binding stores the provider's name, as today. A session on `llama_cpp+club3090-3f2a9c1e77b0` resolves through the registry when it is loaded again, so there is no migration. With the trust entry gone the name does not resolve, and the session's prompt fails naming the artifact; it does not fall back to a mesh peer either.
- **Profiles.** A runtime whose profile has `ProfileProviderMode::Locked` (`crates/agent/src/profile_host.rs`) gets no host-added provider. The check is "the registry holds a provider with `locked = true`" (`RecipeService::host_added_forbidden`), the mark a profile registry gives every provider it declares; so an `overlay` profile that declares providers gets none either, which is the conservative reading.
- **Automatic recipes.** A host-added provider lists no cached files, so picking a cached file (D4) never loads a pinned artifact.

Alternatives:
- A registry per pin, as profiles build: sessions would have to be routed between registries.
- Store the artifact on the session: a session database migration, for what the pins file already holds.
- Trust any signer a recipe names: a recipe can name its own repository, so the signature says nothing about whom to trust.
- Let a pin narrow the match to its digest: every rebuild of a patched build would orphan its recipes (D14).

## Risks / Trade-offs

- **[Risk] A recipe can make the user download many gigabytes from any Hugging Face repository.**
  - Mitigation: nothing downloads without an explicit action that names the size and repository (specs/model-recipe-cli "One question before saving or downloading", specs/model-picker "Enter on a recipe row"). The agent never downloads on selection.
- **[Risk] A catalog host is compromised and serves recipes with harmful settings.**
  - No recipe can set prompts, paths, URLs or credentials, and file references are Hugging Face only. Without a pin, the worst case is a bad-quality setup or a large download the user must still confirm.
  - A recipe that names a pinned build loads nothing until that build is trusted (next risk).
  - Sessions keep the options they were given (D4), so a changed catalog does not alter running sessions.
- **[Risk] A recipe can make QueryMT load native code.** A pinned build is a native plugin with the user's privileges.
  - It is used only when no configured provider runs the recipe.
  - It is never fetched or loaded untrusted. Trust comes from a signature for the signer the host already trusts for its plugins, or from a confirmation that shows the artifact, its digest and what was verified.
  - Trust is per digest, so a catalog that swaps the artifact asks again. `--yes` does not give it. Picking a cached file never reaches a pinned build (D15), and a profile with locked providers gets none.
- **[Risk] A build recipe can set an option the host knows nothing about.** The refused keys stay refused, but a patched build could add an option that takes a path or a URL. The user has already trusted that build's native code, by configuring it or by confirming its pin; an option of it adds no reach the code does not have.
- **[Risk] A provider type is self-reported.** A build can claim any type, and a wrong claim lists recipes it cannot run well. Only builds the user configured or trusted are loaded, and the support check still refuses options the build lacks.
- **[Risk] A patch that changes behaviour without adding an option is invisible to the support check.** A recipe for the base that depends on such a patch is listed as supported on mainline llama.cpp too. Recipes that need a patch must name the build's type.
- **[Risk] `+` in a type name is unverified.** Type names reach static registration, the `factory` key of `providers.toml`, profile locks and, in a host-added provider's name, model ids. Task 13.1 checks this before anything is built on it.
  - Outcome of 13.1: `+` works everywhere checked. `llama_cpp+probe` registers statically and resolves through `PluginRegistry` (`provider_type_with_build_resolves`), parses as the `factory` of a `providers.toml` entry and of a profile pin, and is kept in a profile provider lock (`provider_type_with_build_resolves_in_a_profile_lock`). The agent's model id parser splits `fubar/recipe:x@v` and `llama_cpp+probe-3f2a9c1e77b0/recipe:x` on the first `/` and the recipe selector parser reads both (`model_id_with_build_type_round_trips`).
- **[Risk] Adding providers to a running `PluginRegistry` is the least-sized step.** The registry was written around a fixed configuration; its name listings borrow from it.
- **[Trade-off] A configured build wins over a pin.** A user with an older build of the recipe's type sees "not supported" when an option is missing, or runs a build the recipe was not tested on. The pinned build is not offered. In return recipes survive a rebuild and work on every feature build.
- **[Trade-off] One pin names one artifact.** Feature builds (CUDA, Metal, Vulkan) are separate artifacts, so a pinned recipe brings its build to one of them only. Profiles have the same limit.
- **[Risk] The picked cached file silently becomes a recipe (breaking).** A user who tuned nothing gets different, better-founded settings; a user with a profile for that model keeps the profile's parameters. `--no-recipe` covers `qmt`. Desktop has no switch to run a covered file bare; removing or not having the recipe is the way. Recorded in `CHANGELOG.md`.
- **[Risk] club-3090 recipes are tuned for 24 GB NVIDIA cards.**
  - On Macs they are judged by the unified-memory rule and may be listed although untested there. Their `source` and measured hardware are shown.
  - Mac-specific recipes can be added to `recipes/` by hand next to the converted ones.
- **[Risk] Converted recipes may not behave as on llama-server.** The provider is in-process and builds its own prompt and sampling chain. Entries with a patched chat template are marked experimental (specs/model-recipe-catalogs "Entries that cannot be converted faithfully"). The first conversion is smoke-tested on real hardware before it is published (tasks, group 9).
- **[Risk] The default catalog URL points at this repository's `main` branch.** A push to `main` publishes to every client within a day. The pack check in CI and review are the gate. Moving to a dedicated repository later changes only the default URL.
- **[Risk] `qmt` and the agent write `recipes/providers.toml` at the same time.** Each re-reads the file just before writing and writes atomically, so a trust is lost only when both write within milliseconds; the lost artifact asks again. No cross-process lock.
- **[Trade-off] One download at a time.** Simple to reason about and to cancel; a second recipe has to wait.
- **[Trade-off] GPU memory through `nvidia-smi`.** No plugin contract change, but no figures for AMD or Intel GPUs.
- **[Risk] `sysinfo` and `fs2` behave differently per platform.** Both are only used for a fit hint and a free-space check; a failed read gives `unknown` or skips the check, never an error. Linux and Windows paths are not verified on the macOS development machine; CI covers Linux.

## Migration Plan

- No stored data changes. Existing sessions keep their model ids and parameters.
- Recipe documents written for earlier commits of this unreleased change move `model.provider` to `[provider]` `factory`. The seed recipes, the catalog and the docs example are updated; the old key is refused, not read.
- Old agent, new Desktop: no recipe methods advertised, so the picker behaves as before.
- New agent, old Desktop: recipe entries appear as ordinary models under their provider; picking a ready one works, picking a missing one shows the agent's error text.
- Rollback: revert the packages. Files under `~/.qmt/recipes` are ignored by older versions. Sessions bound to a recipe keep working, because their stored parameters are plain provider options.

## Open Questions

- Should the built-in catalog move to its own repository (`querymt/recipes`) so community recipes do not need a pull request against the main repository? It changes the default URL only.
- Should Desktop get a settings page for catalog sources? `qmt recipes sources` covers it until then.
- How does a recipe for vLLM or another base name its weights? Those engines load a repository snapshot, which the Hugging Face file reference cannot express. No such provider exists in this repository to design against.
- Should a recipe be able to pin one artifact per feature build, so a pinned recipe works on CUDA and on Metal?
- Should the llama.cpp provider take its build name from a build-time setting, so a patched build need not edit `name()`?
- Should users be able to add trusted signers, so their own builds load without a confirmation?
