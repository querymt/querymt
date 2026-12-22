# Model Recipes

A **recipe** is one TOML document that describes one runnable setup of a local model (the `llama_cpp` provider):

- the weight files on Hugging Face (the model, and optionally a vision projector, extra shards and a draft model);
- the provider options to run them with (sampling, context size, KV cache, speculative decoding, reasoning, load options);
- named **variants** (for example "No thinking", "Higher KV precision at 131K context");
- what the machine needs (GPU count, GPU memory, RAM), a status, caveats, measured results and where the recipe comes from.

A recipe is a model: its id is `<provider>/recipe:<id>`, or `<provider>/recipe:<id>@<variant>` for a variant, where `<provider>` is the name of a configured provider that runs the recipe (see [Provider types](#provider-types)). A recipe that several providers run has one model id for each. It is listed, picked, remembered as recent and bound to a mode like any other model.

A recipe can set only the options listed under [Options a recipe may set](#options-a-recipe-may-set). Anything else (system prompt, paths, URLs, credentials, device selection, thread counts, chat template) is refused and the error names the key. Weight files are Hugging Face file references only.

## The recipe document

A recipe is at most **32 KiB**. A key the format does not define, at the top level or in `[provider]`, `[model]`, `[requires]`, a variant or a measured entry, makes the recipe invalid.

### Top-level keys

| Key | Type | Required | Default | Limits |
|---|---|---|---|---|
| `format` | integer | yes | | `1`. A higher number is refused ("needs a newer QueryMT"). |
| `id` | string | yes | | 1–64 characters from `a-z`, `0-9`, `.`, `_`, `-`; starts with a letter or digit. |
| `title` | string | yes | | 1–120 characters. |
| `source` | string | no | none | An `https://` URL naming where the recipe comes from. |
| `author`, `license` | string | no | none | |
| `status` | string | no | `experimental` | `production`, `caveats` or `experimental`. |
| `caveats` | array of strings | no | empty | Each 1–300 characters. `status = "caveats"` needs at least one. |

### `[provider]`

| Key | Type | Required | Default | Meaning |
|---|---|---|---|---|
| `factory` | string | yes | | The provider type the recipe is for: `<base>` or `<base>+<build>`. The base must be `llama_cpp`. See [Provider types](#provider-types). |
| `artifact` | string | no | none | A pinned provider build: `oci://<registry>/<repository>@sha256:<64 hex digits>`. A tag is refused. See [Pinned builds](#pinned-builds). |
| `kind` | string | no | `native` | `native` or `wasm`. Needs `artifact`. |
| `features` | array of strings | no | empty | At most one feature tag of the artifact. Needs `artifact`. |
| `signer` | string | no | none | A GitHub repository `<owner>/<name>` the artifact is signed by. Needs `artifact`. |

`model.provider` is not a key any more: a recipe written for an earlier commit of this change moves it to `[provider]` `factory`.

### `[model]`

| Key | Type | Required | Default | Meaning |
|---|---|---|---|---|
| `ref` | string | yes | | The model file, `hf:<owner>/<repo>:<path>`, ending in `.gguf`. |
| `mmproj` | string | no | none | The vision projector, same form, ending in `.gguf`. |
| `shards` | array of strings | no | empty | Extra shards in load order, same form; any extension. |
| `draft` | string | no | none | The speculative draft model, same form, ending in `.gguf`. Needs `config.speculative`. |
| `revision` | string | no | repository default | The revision all files are fetched and loaded at. It becomes the provider option `revision`, so the provider loads the files of this revision, also the projector it finds in the model's repository. A provider build whose options have no `revision` (llama_cpp 1.2.0 and older) still runs the recipe: it gets no `revision`, fetches the files at the repository default, and the recipe's files count as downloaded where that build fetches them; qmt logs `plugin too old to pin revisions` once. |
| `size_bytes` | integer | no | none | Total size of all files, above 0. Shown before downloading. |

A local path, a URL, a quantization tag (`hf:owner/repo:Q4_K_M`) or a reference without a path is refused.

### `[requires]`

| Key | Type | Default | Meaning |
|---|---|---|---|
| `vram_gb` | number above 0 | none | Memory of each GPU. |
| `gpus` | integer, 1 or more | `1` | How many such GPUs. Needs `vram_gb`. |
| `ram_gb` | number above 0 | none | System memory. |

A recipe *fits* the machine (`yes`, `no` with a reason, or `unknown`). It is `unknown` without `[requires]` or when a figure of the machine cannot be read. A machine figure up to 5% below a requirement meets it. On Apple silicon the GPU shares the system memory: the machine counts as one GPU, and a recipe needs `gpus × vram_gb + ram_gb` of system memory.

### `[[measured]]`

Measured results are shown with the recipe and never change how it runs.

| Key | Type | Required | Limits |
|---|---|---|---|
| `hardware` | string | yes | 1–120 characters. |
| `date` | string | no | `YYYY-MM-DD`. |
| `vram_mib` | integer | no | Above 0. |
| `tokens_per_second` | number | no | Above 0. |
| `note` | string | no | Up to 300 characters. |

## Options a recipe may set

`[config]` (table, default empty) accepts exactly these keys, with the `llama_cpp` provider's types and meanings:

- **Sampling:** `temperature`, `top_p`, `min_p`, `top_k`, `repeat_penalty`, `presence_penalty`, `frequency_penalty`, `penalty_last_n`, `max_tokens`.
- **Reasoning:** `enable_thinking`, `preserve_reasoning`, `thinking_budget`. Not `reasoning_effort`: that is the session's, set in the client for any model, and it replaces a recipe's value, so a recipe is refused when it sets it.
- **Context and cache:** `n_ctx`, `n_batch`, `n_ubatch`, `flash_attention`, `kv_cache_type_k`, `kv_cache_type_v`, `swa_full`.
- **Load:** `n_gpu_layers`, `fit`, `fit_min_ctx`, `fit_margin_mib`, `load_mode`, `lazy_mode`, `override_tensor`, `moe_cache_mib`, `moe_cache_cpu_share`, `moe_cache_fit`, `mmproj_use_gpu`, `text_only` (never load a projector, also not one found in the model's repository: llama.cpp's `--no-mmproj`).
- **Speculative decoding:** `speculative` (table) with `type` (`mtp`, `dflash` or `dflash2`), `n_max`, `n_min`, `p_min` and `probabilistic` (boolean). The draft model is `model.draft`, never `speculative.model`.

Any other key (for example `model`, `revision`, `system`, `chat_template`, `mmproj_path`, `shards`, `lora`, `devices`, `main_gpu`, `tensor_split`, `n_threads`, `seed`, `log`) is refused, and so is a value of the wrong type. The error names the key, for example `config.system`.

When the options are built, the files of `[model]` become provider options: `model`, `mmproj_path`, `shards` and `speculative.model` are the `hf:` references of the recipe's files, and `revision` is `[model] revision`. A recipe applied to a model named on the command line (`qmt -p llama_cpp --model hf:owner/repo:file.gguf`, which uses a recipe for that file unless `--no-recipe` is passed) keeps that model and its default revision: the recipe's `revision` is not applied, so every file of the run, the recipe's `mmproj_path`, `shards` and `speculative.model` included, is fetched at the repository default. The recipe is still matched only when its files are cached at its own revision, so a sidecar that differs between the pin and the default branch may be fetched at load; select the recipe itself (`qmt -r <id>`) to run its pinned files.

## Variants

A recipe may have `[[variant]]` entries:

| Key | Type | Required | Limits |
|---|---|---|---|
| `id` | string | yes | Same characters as the recipe id; unique in the recipe. |
| `name` | string | yes | 1–60 characters. |
| `config` | table | yes | Not empty; the same allowed keys as `[config]`. |

A variant's options replace the recipe's options key by key (a table such as `speculative` is replaced whole). At most one variant applies at a time. Using the recipe without a variant means the recipe's own options.

## Annotated example

<!-- recipe-example -->
```toml
format = 1
id = "qwen4-35b-a3b-q4"
title = "Qwen4 35B A3B, Q4_K_XL, 24 GB card"
source = "https://example.com/recipes/qwen4"
author = "Example"
license = "Apache-2.0"
status = "caveats"                 # production | caveats | experimental
caveats = ["Tested with llama.cpp b9000 only."]

[provider]
factory = "llama_cpp"             # <base> or <base>+<build>

[model]
ref = "hf:unsloth/Qwen4-35B-A3B-GGUF:Qwen4-35B-A3B-UD-Q4_K_XL.gguf"
mmproj = "hf:unsloth/Qwen4-35B-A3B-GGUF:mmproj-F16.gguf"
size_bytes = 23000000000

[requires]
vram_gb = 24                       # one GPU with 24 GB

[config]
temperature = 1.0
top_p = 0.95
top_k = 20
n_ctx = 65536
flash_attention = "enabled"
kv_cache_type_k = "q8_0"
kv_cache_type_v = "q8_0"

[[variant]]
id = "instruct"
name = "No thinking"
[variant.config]
temperature = 0.7
enable_thinking = false

[[measured]]
hardware = "1× RTX 3090"
date = "2026-01-31"
vram_mib = 22290
tokens_per_second = 85.5
```

## Getting and sharing recipes

A **recipe reference** is one of:

- an `https://` URL of a recipe document. It is fetched over HTTPS only (redirects must stay on `https://`), with a 10-second limit and a 32 KiB cap. A file page on `github.com` (`https://github.com/<owner>/<repo>/blob/<ref>/<path>`) is read as that file's raw content. A plain `http://` URL is refused.
- a link `qmt://recipe/<payload>`. The payload is the whole recipe document as unpadded base64url, so a link carries the recipe itself, with no host to fetch from. It is made for chat and e-mail. A link that was cut off or damaged is refused ("the link is damaged or incomplete"). Links are pasted; there is no operating-system handler for `qmt://`.
- a recipe id, looked up in your saved recipes first, then in the catalogs in their configured order.

Every resolved recipe has a **digest**: the SHA-256 of its document bytes, as lowercase hex.

### Saved recipes

Saved recipes are the files `recipes/<id>.toml` in the QueryMT configuration directory (`~/.qmt/recipes/` by default; `QMT_CONFIG_DIR` or `QMT_HOME` move it). Saving writes the exact document under its id.

- A saved recipe takes the place of a catalog recipe with the same id.
- Saving a different document under an id that is already saved is refused unless replacement is asked for; saving the identical document again changes nothing.
- A file in that folder that is not a valid recipe, or whose name differs from its id, is skipped and reported with the file name and the cause.

### Which cached files a recipe covers

A recipe *covers* a cached model file under a provider when that provider runs and supports the recipe and the file's repository and path equal those of `model.ref`. A file under a provider of another engine (for example `mistralrs`) is never covered. When several recipes cover one file, its default recipe is chosen in this order: a recipe for the provider's exact type before one for its base; a saved recipe before a catalog recipe; fit `yes` before `unknown` before `no`; status `production` before `caveats` before `experimental`; then the lowest id.

## Provider types

A provider plugin reports its **type** as `<base>` or `<base>+<build>`: for example `llama_cpp`, and `llama_cpp+club3090` for a patched build. A patched build names itself this way (the literal its factory returns from `name()`). The base is 1–32 characters from `a-z`, `0-9`, `_`; the build is 1–32 characters from `a-z`, `0-9`, `.`, `_`, `-`.

A recipe is matched to providers by their type, **never by the name the provider has in `providers.toml`**:

- a recipe for `llama_cpp` runs on every provider whose type is `llama_cpp` or `llama_cpp+<build>`, whatever the provider is called;
- a recipe for `llama_cpp+club3090` runs only on providers that report exactly that type;
- a provider of another engine (`mistralrs`) runs neither;
- a pin never narrows this: a configured provider of the recipe's type runs the recipe, whatever artifact it was loaded from.

A recipe is listed under every provider that runs it, with one model id each: `llama_cpp/recipe:<id>` and `fubar/recipe:<id>`. A patched build is treated as its base wherever QueryMT's behaviour depends on the provider type (cached GGUF files, the absence of name-based sampling defaults).

**Not supported.** A recipe, and each of its variants, is *supported* on a provider when the provider accepts every option the recipe sets, by name and by value, checked against the provider's own option schema. Otherwise it is *unsupported*, with a reason naming the first option the provider does not accept (for example `dspark_window`, or the value of `speculative.type`). It is *unknown* while the provider's options cannot be read (a pinned build that has not been fetched). One recipe can be supported on one provider and unsupported on another. An unsupported recipe is listed with the reason, cannot be picked, and covers no cached file.

A recipe for `llama_cpp+<build>` may also set options outside [the allowed list](#options-a-recipe-may-set), as options of that build; the keys no recipe may set stay refused. Whether a provider has such an option is decided per provider.

## Pinned builds

A recipe may pin the provider build it needs, in `[provider]`:

```toml
[provider]
factory  = "llama_cpp+club3090"
artifact = "oci://ghcr.io/acme/llama-cpp-club3090@sha256:3f2a9c1e77b0aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
kind     = "native"                # native (default) or wasm
features = ["cuda12.9"]            # at most one
signer   = "acme/llama-cpp-club3090"
```

- The pin is used **only when no configured provider runs the recipe**. QueryMT then offers to load the artifact as a provider of its own, named `<type>-<first 12 hex digits of the digest>` (for example `llama_cpp+club3090-3f2a9c1e77b0`). Without a pin such a recipe has no provider.
- A pinned build is **never fetched or loaded before it is trusted.** An artifact whose signature verifies for the signer QueryMT trusts for its own plugins is trusted without a question. Any other artifact needs your explicit confirmation, shown with the artifact, its digest and what was verified (a signature for the signer the recipe names, no signature, or a signature that could not be checked). `qmt --yes` does not answer that question; `--trust-provider sha256:<digest>` does, for that digest only.
- Trust is kept **per digest**: a recipe that pins another digest asks again.
- The loaded artifact must report the type the recipe names; otherwise it is refused with an error naming both types.
- A profile whose provider mode is `locked` gets no host-added provider.

### `recipes/providers.toml`

The trusted artifacts are `[[provider]]` entries in `recipes/providers.toml` in the QueryMT configuration directory (default none; remove an entry to withdraw trust):

<!-- pins-example -->
```toml
[[provider]]
artifact = "oci://ghcr.io/acme/llama-cpp-club3090@sha256:3f2a9c1e77b0aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
factory  = "llama_cpp+club3090"
kind     = "native"
features = ["cuda12.9"]
signer   = "acme/llama-cpp-club3090"
trust    = "signer"
```

| Key | Type | Required | Default | Meaning |
|---|---|---|---|---|
| `artifact` | string | yes | | `oci://<registry>/<repository>@sha256:<64 hex digits>`; unique in the file. |
| `factory` | string | yes | | The provider type the artifact must report. |
| `kind` | string | no | `native` | `native` or `wasm`; the loaded artifact must match. |
| `features` | array of strings | no | empty | At most one feature tag; the loaded artifact must match. |
| `signer` | string | no | none | A GitHub repository `<owner>/<name>`; required with `trust = "signer"`. |
| `trust` | string | yes | | How the artifact is verified when it is loaded: `host-signer` (its signature must verify for the signer QueryMT trusts for its plugins), `signer` (it must verify for `signer`) or `digest` (only the digest is checked). |

An invalid file is reported with the file and the key (for example `recipes/providers.toml: provider[0].trust`), and none of its entries is used. An artifact that fails a check at load is not loaded, with an error naming the artifact and the check.

## Catalogs

A **catalog** is one JSON file of recipes at an `https://` URL. QueryMT ships with one, named `querymt`; you can add your own.

### The catalog document

A catalog is at most 4 MiB:

```json
{
  "format": 1,
  "name": "my-recipes",
  "recipes": [
    {
      "format": 1,
      "id": "qwen4-q4",
      "title": "Qwen4 Q4",
      "provider": { "factory": "llama_cpp" },
      "model": { "ref": "hf:unsloth/Qwen4-35B-A3B-GGUF:Qwen4-35B-A3B-UD-Q4_K_XL.gguf" },
      "config": { "temperature": 1.0, "top_k": 20 }
    }
  ]
}
```

| Key | Type | Meaning |
|---|---|---|
| `format` | integer | `1`. Another number makes the catalog unusable ("needs a newer QueryMT"). |
| `name` | string, 1–64 characters | The catalog's own name. A configured source is known by the name in `sources.toml`. |
| `recipes` | array | Each entry is a recipe with the same keys as the TOML document, as a JSON object. |

A document that is not valid JSON, or has another format, is unusable as a whole. An invalid recipe inside it is skipped and reported with its id (or its position) and the cause; the other recipes stay available. When two entries have the same id, the first is used and the second is reported.

### Sources: `recipes/sources.toml`

`~/.qmt/recipes/sources.toml` lists the catalogs to use. Without the file only the built-in catalog is used.

<!-- sources-example -->
```toml
# Use the catalog QueryMT ships with (default: true).
builtin = true

# Extra catalogs, after the built-in one, in this order.
[[source]]
name = "club"                              # 1-32 characters from a-z, 0-9, "-"; unique; not "querymt"
url  = "https://example.com/recipes/catalog.json"   # an https:// URL
```

| Key | Type | Default | Meaning |
|---|---|---|---|
| `builtin` | boolean | `true` | Use the built-in catalog `querymt`. |
| `[[source]]` | array of tables | none | Extra catalogs. |
| `source.name` | string | required | 1–32 characters from `a-z`, `0-9`, `-`; unique; not `querymt`. |
| `source.url` | string | required | An `https://` URL of a catalog document. |

An id is looked up in the catalogs in this order, so the built-in catalog wins over a source that has the same id. An invalid `sources.toml` (unknown key, a `url` that is not `https://`, a duplicate or reserved `name`) is reported with the file and the key, none of its sources is used, and the built-in catalog is used. `QMT_RECIPE_CATALOG_URL` replaces the built-in catalog's URL (for mirrors and tests).

### Refresh and offline behaviour

- Each catalog is kept as a local copy, `~/.qmt/recipes/catalogs/<name>.json`. Recipes are always listed from the local copies, without waiting for a fetch.
- A copy older than 24 hours is fetched again over HTTPS (10-second limit). A fetched document that is unusable does not replace the copy; the failure is reported, naming the catalog and the cause.
- QueryMT carries a copy of the built-in catalog from the time it was built. Until the built-in catalog has been fetched once, that copy is used, so a first run without network still lists recipes.

### The built-in catalog

The catalog QueryMT ships with is `recipes/catalog.json` in this repository (name `querymt`). Its default URL is `https://raw.githubusercontent.com/querymt/querymt/main/recipes/catalog.json`; `QMT_RECIPE_CATALOG_URL` overrides it for tests and mirrors.

**Where the recipes come from.** The recipes in `recipes/club-3090/` are converted from the model catalog of [club-3090](https://github.com/noonghunna/club-3090) (Apache-2.0; credit and the converted commit are in `recipes/NOTICE`). Only entries that run on mainline llama.cpp with status production, production with caveats or experimental are converted. Entries for other engines, deprecated and incubating entries, and entries that use a llama.cpp option the provider lacks are skipped. `recipes/club-3090/REPORT.md` lists every converted entry and every skipped entry with its reason. Each converted recipe has `source` set to the club-3090 file it was made from. The field mapping is the table at the top of `scripts/recipes/club3090.py`.

**Re-running the converter.** Do this when club-3090 changes. The script needs PyYAML.

```sh
git clone https://github.com/noonghunna/club-3090 /tmp/club-3090
uv run --with pyyaml python scripts/recipes/club3090.py /tmp/club-3090 \
    --out recipes/club-3090 --report recipes/club-3090/REPORT.md
qmt recipes pack recipes/ -o recipes/catalog.json --name querymt
```

The converter rewrites `recipes/club-3090/` (files of entries that are no longer converted are removed), so keep hand-written recipes outside that folder. Review the diff like any other change, update the commit in `recipes/NOTICE`, and run `cargo nextest run -p querymt-recipes -E 'test(/repository_catalog_is_current/)'`: it fails when a recipe was edited and `recipes/catalog.json` was not rebuilt.

**The Unsloth recipes.** The recipes in `recipes/unsloth/` are generated from the model guides of [Unsloth](https://unsloth.ai/docs/models) by `scripts/recipes/unsloth.py`: one recipe for each memory tier of a guide (a quant, and the GPU memory and RAM it needs), with the guide's sampler settings, a "No thinking" variant and reasoning-effort variants where the model has them. A spec for each model is in `scripts/recipes/unsloth/models/`; it holds what the guide says. The files, their sizes, the pinned commit and the license come from the Hugging Face repository, recorded in `scripts/recipes/unsloth/hub/` so a run is reproducible. Nothing is scraped from the guide pages. A recipe or variant that runs MTP is only generated for quants whose GGUF header lists the MTP (`nextn`) tensors; `--refresh` reads the header of each such file (a range request, no download) and records the answer. A model whose experts do not fit the GPU (Qwen3.8 Flash Next) keeps them in RAM with an `override_tensor` entry for the expert tensors, the same placement as `cpu_moe = true`; without it the fit cannot place the model once the engram override stops it moving layers. A recipe with a multimodal projector sets `fit_margin_mib` to the provider's default 1024 plus the projector's size plus 512 MiB for its compute buffer, rounded up to 256 MiB: the provider's fit does not measure the projector, which loads onto the GPU afterwards. The large models (GLM-5.3-Flash, DeepSeek-V4-Flash-0731) are for one 24 GB GPU plus system RAM, with a context of 64K tokens. They and Qwen3.8 Flash Next set `moe_cache_fit = true`, so the provider picks the MoE cache arguments from the free GPU memory when the model loads: for GLM and DeepSeek it moves the experts to RAM and gives the rest of the GPU to the MoE cache; for Qwen3.8 Flash Next, whose experts are already in RAM, it keeps that placement and sizes the cache and the ubatch. The other models do not set it: Qwen4 35B A3B's n-gram table override counts as a placement given while no expert is in RAM, so the fit could choose nothing; Inkling 2 Mini fits its GPU tiers and leaves `n_ctx` to the layer fit, and with `n_ctx` unset the MoE cache fit would measure the trained context and move every expert to RAM; Qwen3.8 27B is dense. The spec of each model gives the reason, and `recipes/unsloth/REPORT.md` lists it under "MoE cache fit". Parts of a guide QueryMT cannot run yet (DSpark and DFlash drafters, MTP sidecar files) are left out and listed under "Waiting" in `recipes/unsloth/REPORT.md`.

To change a recipe, edit the spec and regenerate; to pick up new files or a new commit, add `--refresh`:

```sh
uv run --with pyyaml python scripts/recipes/unsloth.py \
    --out recipes/unsloth --report recipes/unsloth/REPORT.md   # add --refresh to fetch the listings again
qmt recipes pack recipes/ -o recipes/catalog.json --name querymt
```

**The Swift and GSQ-RCO recipes.** `recipes/ukisai/` and `recipes/ista-daslab/` are written by hand for Qwen4-35B-A3B quants that run on `llama_cpp`: UkisAI's [Swift-Qwen4-35B-A3B](https://huggingface.co/ukisai/Swift-Qwen4-35B-A3B-GGUF) (a reasoning-efficient fine-tune) and ISTA-DASLab's [GSQ-RCO quants of the base model](https://huggingface.co/ISTA-DASLab/Qwen4-35B-A3B-GSQ-RCO-GGUF). There is one recipe for each memory tier: 16 GB (IQ2_S, Q2_K_XL), 24 GB (IQ3_XXS, IQ3_S, IQ4_XS), 32 GB (Q4_K_XL, Q5_K_XL), 48 GB (Q6_K_XL on a 48 GB Mac or 40 GB GPU, Q8_K_XL on a 48 GB GPU) and two 24 GB GPUs (Q6_K_XL). Each has a "No thinking" variant and an "MTP speculative decoding, depth 3" variant. The model is trained and benchmarked at reasoning effort `xhigh`, so pick max effort in the client. They do not set `moe_cache_fit`: they let `fit` choose the context, all layers fit on the GPU, and with `n_ctx` unset the MoE cache fit would measure the trained context and move the experts to RAM.

- The quants of Qwen4 need an n-gram embedding table as their second file. The recipes name the repository's Q8_0 table in `model.shards`, so it is downloaded once and serves every recipe of a repository, and only the first part of a split quant is fetched. The table is read from disk a row at a time and needs no GPU memory.
- Swift changes only the attention layers: its experts, embeddings, MTP layer and n-gram table are byte-identical to base Qwen4, and the GSQ-RCO files use ISTA's per-tensor assignment. ISTA's quality figures for its quants are therefore a close guide to the Swift ones; UkisAI published none for them.
- Recipes that state `[[measured]]` results were run on an RTX 3090 or an Apple M4 Pro with 48 GB; they pin `n_ctx` where that was measured to fit. The other tiers let `fit` choose the context (with `fit_min_ctx` as a floor) and carry a caveat that the fit is estimated. MTP is a variant, not the default: on the M4 Pro it decoded at 0.68 times the speed of plain decoding.

**The Muse Glimmer recipe.** `recipes/meta-models/` is written by hand for Meta's [Muse Glimmer 1.5 30B](https://huggingface.co/meta-models/Muse-Glimmer-1.5-30B-GGUF): the INT4 model as Q4_K, its vision projector and its INT4 DFlash2 drafter, pinned to one repository revision (19.2 GB in all). It is for one 24 GB GPU and runs the drafter with `speculative = { type = "dflash2", n_max = 7, probabilistic = true }`: the drafter is `model.draft`, and `probabilistic` verifies drafts by rejection sampling, which keeps them useful at the recommended temperature of 1.0. A DFlash draft is a sidecar, so the provider skips the memory fit for it and the recipe sets `n_ctx` itself (64K with the projector, q8_0 KV cache); the "Text only" variant drops the projector for 128K, and "Verify drafts by matching" turns `probabilistic` off. It sets `max_tokens = 32768`: without it the provider's default of 256 tokens ends a reply inside the reasoning, and `thinking_budget` is not applied with speculative decoding, so `max_tokens` is the only cap on a runaway reasoning block (a recipe's `max_tokens` is cut to the rest of the context, never refused). The model is trained and benchmarked at reasoning effort `xhigh`, so pick high or xhigh in the client. The recipe is `experimental`: its context is an estimate, not a measurement.

**Adding a hand-written recipe.** Write the recipe (`qmt recipes init` prints a first version), save it as `recipes/<id>.toml`, check it with `qmt recipes show recipes/<id>.toml`, rebuild the catalog with the `qmt recipes pack` command above and commit both files.

```sh
qmt recipes init hf:unsloth/Qwen4-35B-A3B-GGUF:Qwen4-35B-A3B-UD-Q4_K_XL.gguf \
    -o flash_attention=enabled --temperature 1.0 --id qwen4-35b-a3b-q4 > recipes/qwen4-35b-a3b-q4.toml
qmt recipes show recipes/qwen4-35b-a3b-q4.toml
qmt recipes pack recipes/ -o recipes/catalog.json --name querymt
```

### Publishing a catalog

Put recipe files (`*.toml`, in any subfolders) in a folder and build the catalog:

```sh
qmt recipes pack recipes/ -o catalog.json --name my-recipes
```

The build uses the same validation the clients use. It fails, naming the file and the cause, when a file is not a valid recipe or two files have the same id. Recipes are written in id order, so the same folder always gives the same bytes. Host `catalog.json` anywhere over HTTPS and tell users to add it with `qmt recipes sources add <name> <url>`.

## Recipes in the agent

The agent lists every valid saved or catalog recipe as a model under each provider that runs it (see [Provider types](#provider-types)), and offers methods to preview, add, read, remove, trust a pinned build for, and download recipes. Clients such as QueryMT Desktop use only these; the agent advertises them in `querymt/capabilities` (`methods` and `notifications`), and a client should show recipe features only when `querymt/recipes/preview` is listed.

### The `recipe` object on model entries

An entry of `querymt/models` with `source = "recipe"` has `id` = `<provider>/recipe:<recipe id>[@<variant id>]`, `label` = the recipe's title (`<title> (<variant name>)` for a variant) and a `recipe` object. A recipe is listed once under every configured provider whose plugin reports the recipe's type (a recipe for `llama_cpp` runs on `llama_cpp` and on every `llama_cpp+<build>`); a recipe for a build runs only on that build. When no configured provider runs a recipe that has a pin, it is listed under one host-added provider named `<type>-<first 12 digest digits>` (see [Pinned builds](#pinned-builds)); a recipe no provider runs is not listed. A host-added provider lists recipe entries only: no cached file and no other model.

| Field | Type | Meaning |
|---|---|---|
| `id`, `title` | string | The recipe's id and title. |
| `status` | string | `production`, `caveats` or `experimental`. |
| `origin` | string | `saved`, `catalog:<name>` or `peer` (a recipe another node holds, see [Recipes on peers](#recipes-on-peers)). |
| `fit` | string | `yes`, `no` or `unknown`; `fit_reason` says why when `no`. A recipe that does not fit is still listed. |
| `state` | string | `ready` (all files cached), `missing` or `downloading`. |
| `size_bytes` | number | The recipe's `model.size_bytes`, when it states it. |
| `caveat_count` | number | How many caveats the recipe has. |
| `provider_type` | string | The recipe's `provider.factory`. |
| `support` | string | `supported`, `unsupported` or `unknown`: whether this entry's provider accepts the recipe's options. `support_reason` names the option when `unsupported`. An unsupported recipe is still listed. |
| `pin` | `{ artifact, signer?, trusted }` | Set on an entry under a host-added provider: the pinned artifact and whether it is trusted. An untrusted pin has `support = "unknown"`. |
| `model_file` | string | The file name of `model.ref`. |
| `model_repo` | string | The Hugging Face repository of `model.ref`, so a client can search by it. |
| `variant` | `{ id, name }` | Set on the entry of a variant. |
| `download` | `{ bytes_done, bytes_total? }` | Set while the recipe downloads, so a client that connects later sees it. |

A cached GGUF file (`source = "cached"`) that a recipe whose files are all cached covers, under the file's provider, has `default_recipe`, the model id of that recipe. Picking the file's id selects that recipe. A cached file has `takes_recipes = true` when recipes are defined for the base of its provider's type (`llama_cpp`, also for `llama_cpp+<build>`); under `mistralrs` the key is absent, and so is `default_recipe`. A patched build is listed with cached files as its base is.

Selecting a recipe model id (`session/set_config_option` with `configId = "model"`, or `session/set_model`) fails with an invalid-params error whose data has `error` and `message` when the recipe is unknown (`recipe_unknown`), the variant is unknown (`recipe_variant_unknown`, with `variants`), the files are not downloaded (`recipe_not_downloaded`, with `recipe` and `missing_bytes` when known). A recipe on a peer node (see [Recipes on peers](#recipes-on-peers)) fails with the same codes, and its data also has `node` (the peer's ID) and, when the peer has one, `node_label`. It fails the same way when the provider named in the id cannot run the recipe: the provider's type is not the recipe's (`recipe_provider_mismatch`, with `recipe_type` and `provider_type`), the provider's build does not support an option of the recipe (`recipe_not_supported`, with `recipe` and `option`), the provider is a host-added one whose artifact is not trusted (`provider_not_trusted`, with `artifact`), or its pinned artifact cannot be fetched or loaded, or reports another type (`provider_unavailable`, with `artifact`). Nothing is downloaded or fetched by selecting, and an untrusted artifact is never loaded. A provider that does not exist fails as an unknown provider.

### Recipes on peers

A mesh peer's recipes are listed next to yours. A model entry with `source = "recipe"` and a `node_id` is a recipe that node offers: it has `origin = "peer"`, and the node's own `title`, `status`, `fit` (with `fit_reason`), `state` (`ready` or `missing`, never `downloading`), `support` and `variant`. The peer sends a summary and never the recipe document, so `model_repo` and `size_bytes` are left out, `model_file` is an empty string and `caveat_count` is `0`; the last two are placeholders and say nothing about the recipe. `support` is the variant's own on a variant entry. The same recipe id on this node and on a peer is two entries, told apart by `node_id`.

What a client does with one:

- **Pick a variant** from its own row: QueryMT Desktop lists the variants of a peer's `ready` recipe under it, since a peer's recipe has no details to pick them in.
- **Pick it** when it is `ready` on the peer: the session's model becomes `<provider>/recipe:<id>[@<variant>]` on that node. The agent asks the peer for a fresh catalog first and refuses with `recipe_unknown`, `recipe_variant_unknown`, `recipe_not_supported` or `recipe_not_downloaded`, each naming the node (`node`, `node_label`). The peer decides again on every request, so a recipe edited or removed there takes effect at the next prompt (a removed one fails with `recipe_unknown` naming the node: the prompt's error has the peer's code and detail and `node`, the peer's ID).
- **Nothing else.** A peer's recipe has no download, cancel, trust, details, link or TOML: the files, the pinned provider builds and the recipe itself stay under the control of the node that holds them, and no request from another node can add, remove, download, trust or cancel anything there. A recipe that is not ready on the peer reads "Not downloaded on <node>" and cannot be picked; download it on that node.

The state and the fit are the peer's own, read from its machine: weights cached only on the peer read `ready`, and a recipe that needs more GPU memory than the peer has reads "does not fit" with the peer's reason. The session's context window is the one the peer's provider reports for the recipe's options (the recipe's `n_ctx`).

How the sharing node decides, and the grants that apply, are in [Recipes in the model catalog](../agent/mesh.md#recipes-in-the-model-catalog).

### Methods

Every error below is an invalid-params error whose `data` has `error` (a stable code), `message` and the details named here.

| Method | Parameters | Result | Errors |
|---|---|---|---|
| `querymt/recipes/preview` | `reference`: an `https://` URL, a `qmt://recipe/` link or a recipe id | The detail object below. Nothing is saved or downloaded. | `recipe_invalid` (with `key`, the offending key such as `config.system`) for a reference that cannot be read or a recipe that is invalid. |
| `querymt/recipes/add` | `reference`, `digest` (from the preview), `replace` (boolean, default `false`) | `{ id, targets, state }` (and `problem` when no provider runs the recipe). Sends `querymt/models/changed`. | `recipe_changed` when the document's digest is not `digest`; `recipe_exists` when a different recipe is saved under the id and `replace` is false. |
| `querymt/recipes/trustProvider` | `artifact` (a pinned `oci://…@sha256:…` reference), `confirm` (boolean, default `false`) | `{ artifact, trust }`, `trust` being `host-signer`, `signer` or `digest`. The artifact's signature is checked without fetching it; trust is recorded in `recipes/providers.toml` when the signature verifies for QueryMT's trusted signer, or when `confirm` is true. Sends `querymt/models/changed`. | `provider_confirmation_required` (with `artifact`, `digest`, `factory`, `signature` — `verified`, `not_verified` or `unchecked` — and `signed_by` when verified) when the signature does not verify for QueryMT's signer and `confirm` is false: nothing is recorded; `unknown_artifact` when no saved or catalog recipe pins `artifact`. |
| `querymt/recipes/get` | `id` | The detail object plus `toml` (the document) and `link` (its `qmt://recipe/` link). | `recipe_unknown`. |
| `querymt/recipes/remove` | `id` | `{ id }`. Sends `querymt/models/changed`. Downloaded files are kept. | `recipe_not_saved` for an id that is not saved, including a catalog recipe. |
| `querymt/recipes/download` | `id` | `{ id, state }`: `downloading` at once, or `ready` when nothing is missing (no request is made). For a recipe on a host-added provider the pinned artifact is fetched and loaded first (`phase = "provider"`), its reported type is checked against the recipe's, and only then are the files downloaded. | `provider_not_trusted` (with `artifact`) when the recipe runs on a host-added provider whose artifact is not trusted: nothing is fetched; `download_in_progress` (with `recipe`, the one that downloads); `not_enough_disk_space` (with `needed_bytes` and `free_bytes`) when the recipe states `model.size_bytes` and the cache volume has less free space than is missing. |
| `querymt/recipes/cancelDownload` | `id` | `{ id, cancelled }`. Succeeds, and sends nothing, for a recipe that is not downloading. | none |

The detail object of `preview` and `get`:

| Field | Meaning |
|---|---|
| `recipe` | The recipe's fields: `id`, `title`, `status`, `caveats`, `source`, `author`, `license`, `model` (`ref`, `repo`, `file`, `mmproj`, `shards`, `draft`, `revision`, `size_bytes`), `requires`, `measured`, `sets` (the option names and values of `[config]`) and `variants` (`id`, `name`, `sets`). |
| `digest` | SHA-256 of the document; pass it to `add`. |
| `origin` | `saved`, `catalog:<name>`, the host the URL names (`example.com`) or `link`. |
| `fit`, `fit_reason`, `state`, `missing_bytes` | As on the model entry. |
| `saved` | Whether a saved recipe has this id and digest. |
| `saved_conflict` | Whether a different recipe is saved under this id. |
| `targets` | One entry per provider that runs the recipe: `provider` (its name), `model_id` (the id to select), `support` and `support_reason`, and, for a host-added provider, `pin` (`artifact`, `signer?`, `trusted`). Empty, with `problem` naming the recipe's type ("no provider of type `llama_cpp` is set up"), when no provider runs the recipe. |

At most one download runs at a time. `querymt/refreshModels` reads the saved recipes again (a file copied in by hand is listed) and fetches stale catalogs in the background; `querymt/models` never waits for a fetch, and `querymt/models/changed` is sent when a fetched catalog changes the list.

### The progress notification

While a recipe downloads, the agent sends `querymt/recipes/downloadProgress` to every client:

```json
{ "id": "qwen4-q4", "state": "downloading", "bytes_done": 1200000000, "bytes_total": 15408000000, "bytes_per_second": 48000000 }
```

While a pinned provider build is fetched, before the files, `phase` is `provider` (and the byte counts are 0); it is absent while files download. A pinned artifact that reports another type than the recipe's ends the download as `failed`, with an `error` naming both types and no file downloaded. `state` is `downloading`, `completed`, `failed` or `cancelled`. `bytes_done` and `bytes_total` are totals over all the recipe's files; `bytes_total` and `bytes_per_second` are present when known, and a failure carries `error` (naming the file). At most 4 notifications per second are sent, and the final state is always sent. After `completed`, `failed` and `cancelled`, `querymt/models/changed` follows and the recipe's `state` is `ready` or `missing`.
