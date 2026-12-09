# Proposal

## Why

A local GGUF model picked in QueryMT Desktop or run with `qmt` starts with almost no settings, and the few it gets are wrong:

- A picked model starts from empty parameters (`SessionProvider::selection_params` in `crates/agent-runtime/src/session/provider.rs`).
- Any model whose name contains `qwen` then gets `temperature = 0.55, top_p = 1.0` (`crates/agent-services/src/model_heuristics.rs`), on local providers too. Neither value matches what the model's publisher recommends.
- Context size, KV cache precision, speculative decoding and the options added by `add-llama-cpp-load-options` are left to llama.cpp's defaults.
- The settings that make a model good are published as command lines (Unsloth model cards, the club-3090 catalog). There is no way to take such a setup from a link, a catalog or a colleague and run it.
- A setup depends on the build that runs it. Of the 240 club-3090 entries, about 55 need a patched llama.cpp build and about 83 run on vLLM; only 6 convert for mainline llama.cpp. A setup has to say which provider build it is for, and be able to bring that build along.

## What Changes

- **Model recipes.** A recipe is one TOML document that describes one runnable setup of a local model:
  - the weight files on Hugging Face (model, and optionally vision projector, extra shards, draft model);
  - the provider options to run them with;
  - named variants (for example "No thinking", "Higher KV precision at 131K context");
  - what the machine needs (GPU count, GPU memory, RAM), a status, caveats, measured results and where it comes from;
  - the provider type it is for (required), and optionally a pinned provider build.
- **Provider types.** A provider plugin reports its type as `<base>` or `<base>+<build>`, for example `llama_cpp` and `llama_cpp+club3090`. A patched build names itself this way. Recipes are matched to providers by that type, never by the name a provider has in `providers.toml`:
  - a recipe for `llama_cpp` runs on every llama.cpp provider, patched or not;
  - a recipe for `llama_cpp+club3090` runs only on providers that report exactly that type;
  - a recipe is listed under each provider that runs it, and is shown as not supported where that provider's build lacks an option the recipe sets;
  - a patched build is treated as its base wherever QueryMT's behaviour depends on the provider type (cached GGUF files, sampling defaults).
- **Pinned provider builds.** A recipe may pin one OCI artifact by digest. The pin is used only when no configured provider has the recipe's type: QueryMT then offers to load that artifact as a provider of its own.
  - An artifact signed by the signer QueryMT already trusts for its plugins is loaded without a question.
  - Any other artifact needs an explicit confirmation that shows the artifact, its digest and what was verified.
  - Trust is kept per digest in `recipes/providers.toml`.
- **A recipe for a base type may set only a fixed list of provider options.** Sampling, context, KV cache, speculative decoding, reasoning and load options are allowed. A recipe for a build may also set that build's own options. No recipe may set a system prompt, paths, URLs, credentials, device selection, thread counts or a chat template; such a recipe is refused, naming the key. Weight files are Hugging Face file references only.
- **Recipes are models.** A recipe has the model id `<provider>/recipe:<id>`, or `<provider>/recipe:<id>@<variant>` for a variant, one for each provider that runs it. It is listed, picked, remembered as recent and bound to a mode like any other model.
- **Three ways to get a recipe:**
  - an `https://` URL to a recipe file;
  - a self-contained `qmt://recipe/<payload>` link that carries the whole recipe, for chat and e-mail;
  - an id from a catalog.
- **Catalogs.** A catalog is one JSON file of recipes at an `https://` URL. QueryMT ships with one catalog, refreshes catalogs daily, and embeds a copy for first run and offline use. Users can add catalogs of their own.
- **Seed catalog from club-3090.** A converter turns the club-3090 entries that run on mainline llama.cpp into recipes, with attribution (Apache-2.0). Entries for other engines, and entries that need options the provider lacks, are skipped and reported.
- **`qmt` (querymt-cli):**
  - `qmt --recipe <reference>` (`-r`) runs a prompt or a chat with a recipe. It shows what the recipe is, asks once before saving or downloading, downloads with a progress bar and starts.
  - `qmt recipes list | show | add | pull | remove | export | init | pack | update | sources` manage recipes and catalogs.
  - `qmt -r` finds the provider by type. When several providers run the recipe it asks for `--provider`.
  - A pinned build that needs confirmation is asked about separately. `--yes` does not answer that question; `--trust-provider sha256:<digest>` does, for that digest only.
  - **BREAKING** `qmt -p <llama.cpp provider> --model <file>` applies a saved or catalog recipe that matches the file and says so on stderr. `--no-recipe` turns that off. Explicit flags and `-o` values still win.
- **Agent (ACP):**
  - `querymt/models` lists each recipe under every provider that runs it, with its state (ready, not downloaded, downloading), whether it fits this machine, whether that provider's build supports it, and its pin when it needs one.
  - New extension methods preview, add, remove and read recipes, trust a pinned build, and start or cancel a download of weights and of a pinned build. A new notification reports download progress.
  - Picking a recipe on a provider that cannot run it, whose build does not support it, or whose pinned build is not trusted is refused with an error that names the reason.
  - Picking a recipe applies its options to the session. Sessions keep the options they were given, so a later change to the recipe does not change a running session.
  - Picking a recipe whose weights are missing is refused with an error that names the download. The agent never starts a multi-gigabyte download as a side effect of a model change.
  - **BREAKING** Picking a cached GGUF file that a recipe matches applies that recipe. The session then reports the recipe as its model.
  - **BREAKING** Name-based sampling defaults (temperature, top-p, top-k by model name) no longer apply to providers whose type has the base `llama_cpp` or `mistralrs`.
  - Cached GGUF files are listed for patched builds (`llama_cpp+<build>`, `mistralrs+<build>`) as for their base.
- **QueryMT Desktop (querymt-gpui) model picker:**
  - A "Recipes" group lists recipes this machine can run. Each row shows the model, the download size or progress, and the status.
  - Enter on a recipe that is not downloaded starts the download. The row shows progress and can be cancelled. When the download ends, the recipe becomes the model the user asked for.
  - Pasting a recipe URL or link into the search field shows that recipe as a preview. Enter saves it and uses it.
  - Recipe details (main window): what it sets, variants to pick, caveats, measured results, source, "Copy link", "Copy as TOML" and "Remove".
  - A cached file that a listed recipe covers is not listed a second time. A cached file without a recipe is marked "Untuned", under providers recipes apply to.
  - A recipe that several providers run has one row per provider, with the provider's name. A row whose build does not support the recipe says "Not supported" and why.
  - A recipe that needs a pinned build shows a "Pinned provider" badge. Before anything is fetched, the picker asks the agent to trust the build and, when a confirmation is needed, shows the artifact, its digest and what was verified.
- **Plugin host (`querymt`):**
  - An OCI artifact can be verified for the host's signer, for a named signer, or by digest only, chosen per artifact instead of once for the whole host.
  - Providers can be added to a running registry, which is how a trusted pinned build becomes a provider.

## Non-goals

- Bases other than `llama_cpp`. Recipes and matching are keyed by provider type, but a recipe's files and options are defined for `llama_cpp` only. vLLM, SGLang and ExLlamaV3 load repository snapshots, not GGUF files, and need their own plan.
- Publishing patched llama.cpp builds, and converting the club-3090 entries that need them. This change makes such recipes possible; the builds and their recipes come later.
- A pin that narrows the match. A configured provider of the recipe's type runs the recipe, whatever artifact it was loaded from.
- Several pinned artifacts in one recipe (one per feature build, such as CUDA and Metal). A pin names one artifact.
- A user-managed list of trusted signers. Only the signer the host already trusts skips the confirmation.
- Recipes for hosted providers, and moving the remaining name-based defaults (Gemini, GLM, Kimi, MiniMax) out of the binary.
- Fetching a recipe from a mesh peer, and recipes as MCP resources. Models used on a peer keep running with the peer's own settings.
- Recipes committed to a repository (`<repo>/.qmt/recipes`) and any `.agents` protocol entry. The model catalog is per agent, not per workspace.
- A recipe editor in the app. Recipes are edited as files; the app shows, copies, adds and removes them.
- An operating-system handler for `qmt://` links. Links are pasted.
- Signed catalogs. Catalogs are fetched over HTTPS. A recipe without a pin can set only the allowed options, and a pinned build is trusted per artifact, not per catalog.
- A custom chat template in a recipe. The provider accepts a template name only. club-3090 entries that mount a patched template are converted as `experimental`, with a caveat that QueryMT uses the model's own template.
- Reading sampling defaults from GGUF metadata (`general.sampling.*`).
- Deleting downloaded weights, and choosing where they are stored. Downloads go to the Hugging Face cache.
- Reporting GPU memory through the provider plugin interface. Machine memory is read by the host (see design).
- Suggesting a quantization for the machine.

## Capabilities

### New Capabilities
- `model-recipes`: the recipe document. Covers its fields, the provider type and pinned build, which providers run a recipe, whether a provider's build supports it, trusting a pinned build, the options a recipe may set, variants, validation, references and share links, saved recipes, which cached files a recipe covers, and whether a recipe fits the machine.
- `model-recipe-catalogs`: catalogs of recipes. Covers the catalog file, configured sources, refresh and offline behaviour, the embedded copy, building a catalog from a folder, and the seed catalog converted from club-3090.
- `model-recipe-sessions`: recipes in the agent. Covers recipes in the model list under each provider, the recipe extension methods, trusting and loading pinned builds, weights downloads and their progress, what picking a recipe does to a session, and sampling defaults for local providers.
- `model-recipe-cli`: recipes in `qmt`. Covers `--recipe`, choosing the provider, trusting a pinned build, automatic recipes for an explicit model, and the `qmt recipes` commands.

### Modified Capabilities
- `model-picker`: adds the Recipes group, recipe rows and their states, the provider on a row, recipes a build does not support, the confirmation for a pinned build, downloading from the picker, the pasted-reference preview, recipe details, and the "Untuned" mark. No existing requirement changes.

## Impact

- New package `querymt-recipes` (`crates/recipes`): recipe parsing and validation, allowed options per base, provider types and which providers run a recipe, the support check against a provider's option schema, the trusted pins file, references and links, saved recipes, catalogs, matching and machine fit. Depends on `querymt-provider-common` and `querymt-utils`. Added to the workspace members and to `querymt-workspace-hack` (`cargo hakari generate`).
- `querymt` (feature `extism_host`, which holds the OCI loader): a signature policy per pulled artifact, a signature check that fetches nothing, and providers added to a `PluginRegistry` at run time. The reference check for `oci://…@sha256:` moves here from `querymt-agent`. Public Rust API change (additive); existing callers keep the host-wide policy.
- `querymt-utils`: a helper that splits a provider type into base and build. Additive public API.
- `qmt-llama-cpp`: no code change. A patched build changes the name its factory reports.
- `querymt-provider-common`: a cancellable multi-file Hugging Face download with one aggregated progress callback, and a lookup of which files of a reference are already cached. Additive public API.
- `querymt-agent-services`: `ModelDefaults` takes the provider's type and skips name-based sampling defaults for the bases `llama_cpp` and `mistralrs`. Public Rust API change (`ModelDefaults::for_model` signature). **BREAKING** (behaviour).
- `querymt-agent-protocol-types`: the `provider_changed` event gains an optional `model_id`, so a recipe is reported as the model (`#[typeshare]`, additive; stored events without it still load).
- `querymt-agent-runtime` (features `remote`, `oauth`, `plugin-loaders`, `api`):
  - `ModelEntry` gains an optional `recipe` object, `default_recipe` and `takes_recipes` (`#[typeshare]`, additive).
  - New ACP extension methods `querymt/recipes/preview`, `querymt/recipes/add`, `querymt/recipes/remove`, `querymt/recipes/get`, `querymt/recipes/trustProvider`, `querymt/recipes/download`, `querymt/recipes/cancelDownload`, and the notification `querymt/recipes/downloadProgress`. Advertised in `querymt/capabilities`.
  - Trusted pinned builds are registered as providers when the agent starts and when models are refreshed, except in a profile whose provider mode is `locked`.
  - Model selection resolves recipe ids and matching recipes. The `model` session config option reports the session's model id instead of rebuilding it from provider and model. **BREAKING** (ACP behaviour) for cached GGUF files a recipe matches.
- `querymt-agent`: profile provider pins use the reference check now in `querymt`; no behaviour change. The facade and `qmtcode` are rebuilt and tested downstream.
- `querymt-cli` (`qmt`): the `--recipe`/`-r`, `--no-recipe` and `--trust-provider` flags and the `recipes` subcommand. `--recipe` may be combined with `--provider`. **BREAKING** (behaviour) for explicit llama.cpp models a recipe matches.
- `querymt-gpui`: `src/store.rs` (recipe fields on models, downloads, pending pick), `src/ui/model_picker.rs` (group, rows, preview, details), the composer and quick panel model labels, `knowledge/ui.md`. Runs unchanged against agents without recipe support.
- New user files under `~/.qmt/recipes/`: saved recipes (`<id>.toml`), `sources.toml` (TOML config, new), `providers.toml` (trusted pinned builds, TOML, new), cached catalogs (`catalogs/<name>.json`).
- New repository content: `recipes/` (seed recipes, `catalog.json`, `NOTICE`), `scripts/recipes/club3090.py`.
- Network: catalogs and recipe URLs are fetched over HTTPS by the agent and by `qmt`. Weights are downloaded from Hugging Face only after the user asks. A pinned build's signature is checked at its OCI registry when the user acts on the recipe, and the build is fetched only after it is trusted.
- Dependencies: `sysinfo` (already in `Cargo.lock`) for RAM, `fs2` (already in `Cargo.lock`) for free disk space and `jsonschema` (already in `Cargo.lock`) for the support check, all in `querymt-recipes`.
- No session DB schema change, no Extism or native plugin contract change, no Python binding change.
- Docs: `docs/docs/core/recipes.md` (new), `docs/docs/cli/index.md`, `docs/docs/core/available-providers.md`, `CHANGELOG.md` ("Unreleased").
