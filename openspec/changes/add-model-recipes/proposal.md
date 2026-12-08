# Proposal

## Why

A local GGUF model picked in QueryMT Desktop or run with `qmt` starts with almost no settings, and the few it gets are wrong:

- A picked model starts from empty parameters (`SessionProvider::selection_params` in `crates/agent-runtime/src/session/provider.rs`).
- Any model whose name contains `qwen` then gets `temperature = 0.55, top_p = 1.0` (`crates/agent-services/src/model_heuristics.rs`), on local providers too. Neither value matches what the model's publisher recommends.
- Context size, KV cache precision, speculative decoding and the options added by `add-llama-cpp-load-options` are left to llama.cpp's defaults.
- The settings that make a model good are published as command lines (Unsloth model cards, the club-3090 catalog). There is no way to take such a setup from a link, a catalog or a colleague and run it.

## What Changes

- **Model recipes.** A recipe is one TOML document that describes one runnable setup of a local model:
  - the weight files on Hugging Face (model, and optionally vision projector, extra shards, draft model);
  - the provider options to run them with;
  - named variants (for example "No thinking", "Higher KV precision at 131K context");
  - what the machine needs (GPU count, GPU memory, RAM), a status, caveats, measured results and where it comes from.
- **Recipes may set only a fixed list of provider options.** Sampling, context, KV cache, speculative decoding, reasoning and load options are allowed. A recipe that sets anything else (system prompt, paths, URLs, credentials, device selection, thread counts, chat template) is refused, naming the key. Weight files are Hugging Face file references only.
- **Recipes are models.** A recipe has the model id `<provider>/recipe:<id>`, or `<provider>/recipe:<id>@<variant>` for a variant. It is listed, picked, remembered as recent and bound to a mode like any other model.
- **Three ways to get a recipe:**
  - an `https://` URL to a recipe file;
  - a self-contained `qmt://recipe/<payload>` link that carries the whole recipe, for chat and e-mail;
  - an id from a catalog.
- **Catalogs.** A catalog is one JSON file of recipes at an `https://` URL. QueryMT ships with one catalog, refreshes catalogs daily, and embeds a copy for first run and offline use. Users can add catalogs of their own.
- **Seed catalog from club-3090.** A converter turns the club-3090 entries that run on mainline llama.cpp into recipes, with attribution (Apache-2.0). Entries for other engines, and entries that need options the provider lacks, are skipped and reported.
- **`qmt` (querymt-cli):**
  - `qmt --recipe <reference>` (`-r`) runs a prompt or a chat with a recipe. It shows what the recipe is, asks once before saving or downloading, downloads with a progress bar and starts.
  - `qmt recipes list | show | add | pull | remove | export | init | pack | update | sources` manage recipes and catalogs.
  - **BREAKING** `qmt -p <llama.cpp provider> --model <file>` applies a saved or catalog recipe that matches the file and says so on stderr. `--no-recipe` turns that off. Explicit flags and `-o` values still win.
- **Agent (ACP):**
  - `querymt/models` lists recipes with their state: ready, not downloaded, downloading, and whether they fit this machine.
  - New extension methods preview, add, remove and read recipes, and start or cancel a weights download. A new notification reports download progress.
  - Picking a recipe applies its options to the session. Sessions keep the options they were given, so a later change to the recipe does not change a running session.
  - Picking a recipe whose weights are missing is refused with an error that names the download. The agent never starts a multi-gigabyte download as a side effect of a model change.
  - **BREAKING** Picking a cached GGUF file that a recipe matches applies that recipe. The session then reports the recipe as its model.
  - **BREAKING** Name-based sampling defaults (temperature, top-p, top-k by model name) no longer apply to the `llama_cpp` and `mistralrs` providers.
- **QueryMT Desktop (querymt-gpui) model picker:**
  - A "Recipes" group lists recipes this machine can run. Each row shows the model, the download size or progress, and the status.
  - Enter on a recipe that is not downloaded starts the download. The row shows progress and can be cancelled. When the download ends, the recipe becomes the model the user asked for.
  - Pasting a recipe URL or link into the search field shows that recipe as a preview. Enter saves it and uses it.
  - Recipe details (main window): what it sets, variants to pick, caveats, measured results, source, "Copy link", "Copy as TOML" and "Remove".
  - A cached file that a listed recipe covers is not listed a second time. A cached file without a recipe is marked "Untuned".

## Non-goals

- Engines other than llama.cpp. club-3090's vLLM, SGLang, ExLlamaV3 and custom-engine entries need their own plan.
- Recipes for hosted providers, and moving the remaining name-based defaults (Gemini, GLM, Kimi, MiniMax) out of the binary.
- Fetching a recipe from a mesh peer, and recipes as MCP resources. Models used on a peer keep running with the peer's own settings.
- Recipes committed to a repository (`<repo>/.qmt/recipes`) and any `.agents` protocol entry. The model catalog is per agent, not per workspace.
- A recipe editor in the app. Recipes are edited as files; the app shows, copies, adds and removes them.
- An operating-system handler for `qmt://` links. Links are pasted.
- Signed catalogs. Catalogs are fetched over HTTPS, and recipes can set only the allowed options.
- A custom chat template in a recipe. The provider accepts a template name only. club-3090 entries that mount a patched template are converted as `experimental`, with a caveat that QueryMT uses the model's own template.
- Reading sampling defaults from GGUF metadata (`general.sampling.*`).
- Deleting downloaded weights, and choosing where they are stored. Downloads go to the Hugging Face cache.
- Reporting GPU memory through the provider plugin interface. Machine memory is read by the host (see design).
- Suggesting a quantization for the machine.

## Capabilities

### New Capabilities
- `model-recipes`: the recipe document. Covers its fields, the options a recipe may set, variants, validation, references and share links, saved recipes, which cached files a recipe covers, and whether a recipe fits the machine.
- `model-recipe-catalogs`: catalogs of recipes. Covers the catalog file, configured sources, refresh and offline behaviour, the embedded copy, building a catalog from a folder, and the seed catalog converted from club-3090.
- `model-recipe-sessions`: recipes in the agent. Covers recipes in the model list, the recipe extension methods, weights downloads and their progress, what picking a recipe does to a session, and sampling defaults for local providers.
- `model-recipe-cli`: recipes in `qmt`. Covers `--recipe`, automatic recipes for an explicit model, and the `qmt recipes` commands.

### Modified Capabilities
- `model-picker`: adds the Recipes group, recipe rows and their states, downloading from the picker, the pasted-reference preview, recipe details, and the "Untuned" mark. No existing requirement changes.

## Impact

- New package `querymt-recipes` (`crates/recipes`): recipe parsing and validation, allowed options per provider, references and links, saved recipes, catalogs, matching and machine fit. Depends on `querymt-provider-common` and `querymt-utils`. Added to the workspace members and to `querymt-workspace-hack` (`cargo hakari generate`).
- `querymt-provider-common`: a cancellable multi-file Hugging Face download with one aggregated progress callback, and a lookup of which files of a reference are already cached. Additive public API.
- `querymt-agent-services`: `ModelDefaults` takes the provider's factory name and skips name-based sampling defaults for `llama_cpp` and `mistralrs`. Public Rust API change (`ModelDefaults::for_model` signature). **BREAKING** (behaviour).
- `querymt-agent-protocol-types`: the `provider_changed` event gains an optional `model_id`, so a recipe is reported as the model (`#[typeshare]`, additive; stored events without it still load).
- `querymt-agent-runtime` (features `remote`, `oauth`, `plugin-loaders`, `api`):
  - `ModelEntry` gains an optional `recipe` object (`#[typeshare]`, additive).
  - New ACP extension methods `querymt/recipes/preview`, `querymt/recipes/add`, `querymt/recipes/remove`, `querymt/recipes/get`, `querymt/recipes/download`, `querymt/recipes/cancelDownload`, and the notification `querymt/recipes/downloadProgress`. Advertised in `querymt/capabilities`.
  - Model selection resolves recipe ids and matching recipes. The `model` session config option reports the session's model id instead of rebuilding it from provider and model. **BREAKING** (ACP behaviour) for cached GGUF files a recipe matches.
- `querymt-agent`: no code of its own changes; the facade and `qmtcode` are rebuilt and tested downstream.
- `querymt-cli` (`qmt`): the `--recipe`/`-r` and `--no-recipe` flags and the `recipes` subcommand. **BREAKING** (behaviour) for explicit llama.cpp models a recipe matches.
- `querymt-gpui`: `src/store.rs` (recipe fields on models, downloads, pending pick), `src/ui/model_picker.rs` (group, rows, preview, details), the composer and quick panel model labels, `knowledge/ui.md`. Runs unchanged against agents without recipe support.
- New user files under `~/.qmt/recipes/`: saved recipes (`<id>.toml`), `sources.toml` (TOML config, new), cached catalogs (`catalogs/<name>.json`).
- New repository content: `recipes/` (seed recipes, `catalog.json`, `NOTICE`), `scripts/recipes/club3090.py`.
- Network: catalogs and recipe URLs are fetched over HTTPS by the agent and by `qmt`. Weights are downloaded from Hugging Face only after the user asks.
- Dependencies: `sysinfo` (already in `Cargo.lock`) for RAM and `fs2` (already in `Cargo.lock`) for free disk space, both in `querymt-recipes`.
- No session DB schema change, no Extism or native plugin contract change, no Python binding change.
- Docs: `docs/docs/core/recipes.md` (new), `docs/docs/cli/index.md`, `docs/docs/core/available-providers.md`, `CHANGELOG.md` ("Unreleased").
