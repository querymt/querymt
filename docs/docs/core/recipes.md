# Model Recipes

A **recipe** is one TOML document that describes one runnable setup of a local model (the `llama_cpp` provider):

- the weight files on Hugging Face (the model, and optionally a vision projector, extra shards and a draft model);
- the provider options to run them with (sampling, context size, KV cache, speculative decoding, reasoning, load options);
- named **variants** (for example "No thinking", "Higher KV precision at 131K context");
- what the machine needs (GPU count, GPU memory, RAM), a status, caveats, measured results and where the recipe comes from.

A recipe is a model: its id is `<provider>/recipe:<id>`, or `<provider>/recipe:<id>@<variant>` for a variant, where `<provider>` is the name of your configured `llama_cpp` provider. It is listed, picked, remembered as recent and bound to a mode like any other model.

A recipe can set only the options listed under [Options a recipe may set](#options-a-recipe-may-set). Anything else (system prompt, paths, URLs, credentials, device selection, thread counts, chat template) is refused and the error names the key. Weight files are Hugging Face file references only.

## The recipe document

A recipe is at most **32 KiB**. A key the format does not define, at the top level or in `[model]`, `[requires]`, a variant or a measured entry, makes the recipe invalid.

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

### `[model]`

| Key | Type | Required | Default | Meaning |
|---|---|---|---|---|
| `provider` | string | yes | | Must be `llama_cpp`. |
| `ref` | string | yes | | The model file, `hf:<owner>/<repo>:<path>`, ending in `.gguf`. |
| `mmproj` | string | no | none | The vision projector, same form, ending in `.gguf`. |
| `shards` | array of strings | no | empty | Extra shards in load order, same form; any extension. |
| `draft` | string | no | none | The speculative draft model, same form, ending in `.gguf`. Needs `config.speculative`. |
| `revision` | string | no | repository default | The revision all files are fetched at. |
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
- **Reasoning:** `enable_thinking`, `preserve_reasoning`, `thinking_budget`.
- **Context and cache:** `n_ctx`, `n_batch`, `n_ubatch`, `flash_attention`, `kv_cache_type_k`, `kv_cache_type_v`, `swa_full`.
- **Load:** `n_gpu_layers`, `fit`, `fit_min_ctx`, `fit_margin_mib`, `load_mode`, `lazy_mode`, `override_tensor`, `moe_cache_mib`, `moe_cache_cpu_share`, `mmproj_use_gpu`.
- **Speculative decoding:** `speculative` (table) with `type`, `n_max`, `n_min`, `p_min`. The draft model is `model.draft`, never `speculative.model`.

Any other key (for example `model`, `system`, `chat_template`, `mmproj_path`, `shards`, `lora`, `devices`, `main_gpu`, `tensor_split`, `n_threads`, `seed`, `log`) is refused, and so is a value of the wrong type. The error names the key, for example `config.system`.

When the options are built, the files of `[model]` become provider options: `model`, `mmproj_path`, `shards` and `speculative.model` are the `hf:` references of the recipe's files.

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

[model]
provider = "llama_cpp"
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

A recipe *covers* a cached model file when the file's repository and path equal those of `model.ref`. When several recipes cover one file, its default recipe is chosen in this order: a saved recipe before a catalog recipe; fit `yes` before `unknown` before `no`; status `production` before `caveats` before `experimental`; then the lowest id.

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
      "model": { "provider": "llama_cpp", "ref": "hf:unsloth/Qwen4-35B-A3B-GGUF:Qwen4-35B-A3B-UD-Q4_K_XL.gguf" },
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

### Publishing a catalog

Put recipe files (`*.toml`, in any subfolders) in a folder and build the catalog:

```sh
qmt recipes pack recipes/ -o catalog.json --name my-recipes
```

The build uses the same validation the clients use. It fails, naming the file and the cause, when a file is not a valid recipe or two files have the same id. Recipes are written in id order, so the same folder always gives the same bytes. Host `catalog.json` anywhere over HTTPS and tell users to add it with `qmt recipes sources add <name> <url>`.
