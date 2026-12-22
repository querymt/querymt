# model-recipes Specification

## Purpose

Defines the model recipe: one TOML document describing a runnable setup of a local model, with the provider type it is for, its weight files, provider options, variants and machine requirements. Covers validation, which providers run a recipe and whether their build supports it, pinned provider builds and trusting them, references and share links, saved recipes, which cached files a recipe covers and whether it fits the machine.

## Requirements

### Requirement: Recipe identity fields
A recipe SHALL be a TOML document of at most 32 KiB with these top-level keys:
- `format` (integer, required): `1`.
- `id` (string, required): 1–64 characters from `a-z`, `0-9`, `.`, `_`, `-`, starting with a letter or digit.
- `title` (string, required): 1–120 characters.
- `source` (string, optional): an `https://` URL naming where the recipe comes from.
- `author`, `license` (strings, optional).

A missing or invalid key SHALL make the recipe invalid, with an error naming the key.

#### Scenario: Minimal recipe is valid
- **WHEN** a document has `format = 1`, `id = "qwen4-q4"`, `title = "Qwen4 Q4"`, `provider.factory = "llama_cpp"` and a valid `[model]` table
- **THEN** it is a valid recipe with status `experimental`, no pin, no variants and no requirements

#### Scenario: Id with invalid characters refused
- **WHEN** a document has `id = "Qwen4 Q4"`
- **THEN** the recipe is invalid with an error naming `id` and the allowed characters

#### Scenario: Newer format refused
- **WHEN** a document has `format = 2`
- **THEN** the recipe is invalid with an error saying it needs a newer QueryMT

#### Scenario: Oversized document refused
- **WHEN** a document is larger than 32 KiB
- **THEN** it is refused with an error naming the 32 KiB limit, without being parsed

### Requirement: Recipe status and caveats
A recipe SHALL accept `status` (string, default `experimental`): `production`, `caveats` or `experimental`, and `caveats` (array of strings, default empty, each 1–300 characters). `status = "caveats"` SHALL require at least one caveat. Any other `status` value SHALL make the recipe invalid, with an error naming `status` and the accepted values.

#### Scenario: Caveats status without a caveat refused
- **WHEN** a document has `status = "caveats"` and no `caveats`
- **THEN** the recipe is invalid with an error naming `caveats`

#### Scenario: Unknown status refused
- **WHEN** a document has `status = "stable"`
- **THEN** the recipe is invalid with an error naming `status` and listing `production`, `caveats` and `experimental`

### Requirement: Recipe provider type
A recipe SHALL have a `[provider]` table with `provider.factory` (string, required): the provider type the recipe is for, written `<base>` or `<base>+<build>`. `<base>` is 1–32 characters from `a-z`, `0-9`, `_`. `<build>` is 1–32 characters from `a-z`, `0-9`, `.`, `_`, `-`. The base SHALL be `llama_cpp`. A missing key, a malformed type or another base SHALL make the recipe invalid, with an error naming `provider.factory` and the accepted base.

#### Scenario: Unsupported provider refused
- **WHEN** a recipe has `provider.factory = "vllm"`
- **THEN** the recipe is invalid with an error naming `provider.factory` and `llama_cpp`

#### Scenario: Recipe for a patched build accepted
- **WHEN** a recipe has `provider.factory = "llama_cpp+club3090"`
- **THEN** the recipe is valid, for the base `llama_cpp` and the build `club3090`

#### Scenario: Recipe without a provider type refused
- **WHEN** a document has no `[provider]` table
- **THEN** the recipe is invalid with an error naming `provider.factory`

#### Scenario: Malformed provider type refused
- **WHEN** a recipe has `provider.factory = "llama_cpp+"`
- **THEN** the recipe is invalid with an error naming `provider.factory` and the form `<base>+<build>`

### Requirement: Pinned provider build
`[provider]` SHALL also accept a pin:
- `provider.artifact` (string, optional): `oci://<registry>/<repository>@sha256:<64 hex digits>`.
- `provider.kind` (string, default `native`): `native` or `wasm`.
- `provider.features` (array of strings, default empty, at most one).
- `provider.signer` (string, optional): a GitHub repository `<owner>/<name>`.

An artifact without a digest, or another pin key without `artifact`, SHALL make the recipe invalid, naming the key.

#### Scenario: Pin with a digest accepted
- **WHEN** a recipe has `provider.artifact = "oci://ghcr.io/acme/llama-cpp-club3090@sha256:<64 hex digits>"` and `provider.signer = "acme/llama-cpp-club3090"`
- **THEN** the recipe is valid and has a pin of kind `native`

#### Scenario: Pin by tag refused
- **WHEN** a recipe has `provider.artifact = "oci://ghcr.io/acme/llama-cpp-club3090:v1"`
- **THEN** the recipe is invalid with an error naming `provider.artifact` that asks for `@sha256:`

#### Scenario: Signer without an artifact refused
- **WHEN** a recipe has `provider.signer` and no `provider.artifact`
- **THEN** the recipe is invalid with an error naming `provider.signer` and `provider.artifact`

### Requirement: Which providers run a recipe
A provider SHALL run a recipe by the type its plugin reports, whatever name the provider is configured under. A recipe for `<base>` SHALL run on every provider whose type is `<base>` or `<base>+<build>`. A recipe for `<base>+<build>` SHALL run only on providers whose type is exactly that. A pin SHALL NOT narrow this: a configured provider of the recipe's type runs the recipe whatever artifact it was loaded from.

#### Scenario: Provider named freely
- **GIVEN** a provider configured as `fubar` whose plugin reports `llama_cpp`
- **WHEN** a recipe for `llama_cpp` is matched
- **THEN** `fubar` runs it

#### Scenario: Base recipe on a patched build
- **GIVEN** a provider whose plugin reports `llama_cpp+club3090`
- **WHEN** a recipe for `llama_cpp` is matched
- **THEN** that provider runs it

#### Scenario: Build recipe on the base provider
- **GIVEN** a provider whose plugin reports `llama_cpp`
- **WHEN** a recipe for `llama_cpp+club3090` is matched
- **THEN** that provider does not run it

#### Scenario: Provider of another engine
- **GIVEN** a provider whose plugin reports `mistralrs`
- **WHEN** a recipe for `llama_cpp` is matched
- **THEN** that provider does not run it

#### Scenario: Pin does not narrow the match
- **GIVEN** a provider whose plugin reports `llama_cpp+club3090`, loaded from another artifact than the recipe pins
- **WHEN** a recipe for `llama_cpp+club3090` with a pin is matched
- **THEN** that provider runs it, and the pin is not used

### Requirement: Recipe on a host-added provider
When no configured provider runs a recipe and the recipe has a pin, the recipe SHALL run on a host-added provider that loads the pinned artifact, named `<type>-<first 12 hex digits of the digest>`. Without a pin such a recipe SHALL have no provider. A host-added provider SHALL be used only once its artifact is trusted, and SHALL be refused, with an error naming both types, when the artifact reports another type than the recipe's.

#### Scenario: Pinned recipe without a configured build
- **GIVEN** no configured provider reports `llama_cpp+club3090`
- **WHEN** a recipe for `llama_cpp+club3090` pinned to a digest starting `3f2a9c1e77b0` is matched
- **THEN** it runs on the host-added provider `llama_cpp+club3090-3f2a9c1e77b0`

#### Scenario: Build recipe without a pin or a provider
- **GIVEN** no configured provider reports `llama_cpp+club3090`
- **WHEN** a recipe for `llama_cpp+club3090` without a pin is matched
- **THEN** it has no provider

#### Scenario: Artifact reports another type
- **GIVEN** a trusted pinned artifact whose plugin reports `llama_cpp`
- **WHEN** it is loaded for a recipe for `llama_cpp+club3090`
- **THEN** the provider is refused with an error naming `llama_cpp+club3090` and `llama_cpp`

### Requirement: Trusting a pinned artifact
A pinned artifact SHALL be trusted without a question only when its signature verifies for the signer QueryMT trusts for its own provider plugins. Any other artifact SHALL need the user's explicit confirmation, given after being shown the artifact, its digest, and whether a signature verified and for which signer. Trust SHALL be recorded per digest: a recipe that pins another digest needs trust again.

#### Scenario: Artifact signed by the trusted signer
- **WHEN** a pinned artifact's signature verifies for the signer QueryMT trusts for its plugins
- **THEN** the artifact is trusted and no confirmation is asked

#### Scenario: Artifact signed by the signer the recipe names
- **GIVEN** a recipe with `provider.signer = "acme/llama-cpp-club3090"`, which QueryMT does not trust for its plugins
- **WHEN** the artifact's signature verifies for that signer
- **THEN** confirmation is needed, and what is shown says the signature verified for `acme/llama-cpp-club3090`

#### Scenario: Artifact without a signature
- **WHEN** a pinned artifact has no signature that verifies
- **THEN** confirmation is needed, and what is shown says no signature verified

#### Scenario: Signature cannot be checked
- **WHEN** the artifact's registry cannot be reached
- **THEN** confirmation is needed, and what is shown says the signature could not be checked

#### Scenario: Recipe pins a new digest
- **GIVEN** a recipe's pinned artifact is trusted
- **WHEN** the recipe changes to pin another digest
- **THEN** the new artifact is not trusted until it is trusted on its own

### Requirement: Trusted pins file
Trusted artifacts SHALL be kept in `recipes/providers.toml` in the QueryMT configuration directory as `[[provider]]` entries (default none):
- `artifact` (string, required, unique): as `provider.artifact`.
- `factory` (string, required): the provider type.
- `kind`, `features`, `signer`: as in a recipe's pin.
- `trust` (string, required): `host-signer`, `signer` or `digest`.

An invalid file SHALL be reported naming the file and the key, and none of its entries SHALL be used.

#### Scenario: No pins file
- **WHEN** `recipes/providers.toml` does not exist
- **THEN** no pinned artifact is trusted

#### Scenario: Trust entry removed by hand
- **GIVEN** a trusted artifact's entry is deleted from `recipes/providers.toml`
- **WHEN** recipes are read again
- **THEN** that artifact is not trusted

#### Scenario: Invalid pins file
- **WHEN** an entry of `recipes/providers.toml` has `trust = "always"`
- **THEN** an error names `recipes/providers.toml` and `provider[0].trust`, and no pinned artifact is trusted

### Requirement: How a trusted artifact is verified when loaded
A trusted artifact SHALL be loaded only when it matches its entry's digest, `kind` and `features`, and by its `trust`: with `host-signer` its signature SHALL verify for the signer QueryMT trusts for its plugins; with `signer` it SHALL verify for the entry's `signer`, which is then required; with `digest` no signature is checked. An artifact that fails a check SHALL NOT be loaded, with an error naming the artifact and the check.

#### Scenario: Confirmed unsigned artifact loads
- **GIVEN** an entry with `trust = "digest"`
- **WHEN** its artifact is fetched and matches the digest
- **THEN** it is loaded without a signature check

#### Scenario: Signature no longer verifies at load
- **GIVEN** an entry with `trust = "signer"` and `signer = "acme/llama-cpp-club3090"`
- **WHEN** the artifact's signature does not verify for that signer
- **THEN** the artifact is not loaded, with an error naming the artifact and the signer

### Requirement: Recipe model file
A recipe SHALL have a `[model]` table with `model.ref` (string, required), the model file. A recipe without it SHALL be invalid, with an error naming `model.ref`.

#### Scenario: Missing model file refused
- **WHEN** a recipe's `[model]` table has no `ref`
- **THEN** the recipe is invalid with an error naming `model.ref`

### Requirement: Recipe companion files
`[model]` SHALL also accept:
- `model.mmproj` (string, optional): the vision projector.
- `model.shards` (array of strings, default empty): extra shards, in load order.
- `model.draft` (string, optional): the speculative draft model.
- `model.revision` (string, optional): the repository revision all files are fetched at.
- `model.size_bytes` (integer above 0, optional): the total size of all files.

#### Scenario: Recipe with projector and shard
- **WHEN** a recipe sets `model.ref`, `model.mmproj` and one entry in `model.shards`
- **THEN** the recipe names three files to download and load

#### Scenario: Size of zero refused
- **WHEN** a recipe has `model.size_bytes = 0`
- **THEN** the recipe is invalid with an error naming `model.size_bytes`

### Requirement: Recipe files are Hugging Face file references
`model.ref`, `model.mmproj`, `model.draft` and every `model.shards` entry SHALL have the form `hf:<owner>/<repo>:<path>`, where `<path>` names one file in the repository. `model.ref`, `model.mmproj` and `model.draft` SHALL end in `.gguf`. A local path, a URL, a quantization tag or a reference without a path SHALL make the recipe invalid, with an error naming the key.

#### Scenario: Local path refused
- **WHEN** a recipe has `model.ref = "/models/qwen.gguf"`
- **THEN** the recipe is invalid with an error naming `model.ref` that asks for `hf:<owner>/<repo>:<path>`

#### Scenario: Quantization tag refused
- **WHEN** a recipe has `model.ref = "hf:unsloth/Qwen4-35B-A3B-GGUF:Q4_K_M"`
- **THEN** the recipe is invalid with an error naming `model.ref` that asks for a file name ending in `.gguf`

#### Scenario: Shard with another extension accepted
- **WHEN** a recipe has `model.shards = ["hf:unsloth/Qwen4-35B-A3B-GGUF:engram/Qwen4-35B-A3B-engram-Q8_0.gguf_file"]`
- **THEN** the shard reference is valid

### Requirement: Sampling and reasoning options a recipe may set
A recipe SHALL set provider options in `[config]` (table, default empty). It SHALL accept the sampling keys `temperature`, `top_p`, `min_p`, `top_k`, `repeat_penalty`, `presence_penalty`, `frequency_penalty`, `penalty_last_n` and `max_tokens`, and the reasoning keys `enable_thinking`, `preserve_reasoning` and `thinking_budget`, with the provider's types and meanings.

#### Scenario: Sampling options accepted
- **WHEN** `[config]` sets `temperature = 1.0`, `top_p = 0.95`, `top_k = 20` and `presence_penalty = 1.5`
- **THEN** the recipe is valid and carries those four options

#### Scenario: Reasoning options accepted
- **WHEN** `[config]` sets `enable_thinking = false` and `thinking_budget = 32768`
- **THEN** the recipe is valid and carries those two options

#### Scenario: Empty config accepted
- **WHEN** a recipe has no `[config]` table
- **THEN** the recipe is valid and sets no options

### Requirement: Context and cache options a recipe may set
`[config]` SHALL also accept the context and cache keys `n_ctx`, `n_batch`, `n_ubatch`, `flash_attention`, `kv_cache_type_k`, `kv_cache_type_v` and `swa_full`, with the provider's types and meanings.

#### Scenario: Context and cache options accepted
- **WHEN** `[config]` sets `n_ctx = 131072`, `flash_attention = "enabled"` and `kv_cache_type_k = "q8_0"`
- **THEN** the recipe is valid and carries those three options

### Requirement: Load and speculative options a recipe may set
`[config]` SHALL also accept:
- load: `n_gpu_layers`, `fit`, `fit_min_ctx`, `fit_margin_mib`, `load_mode`, `lazy_mode`, `override_tensor`, `moe_cache_mib`, `moe_cache_cpu_share`, `mmproj_use_gpu`;
- `speculative` (table) with `type`, `n_max`, `n_min` and `p_min`.

`model.draft` SHALL require `speculative` in the effective options, and SHALL be loaded as the speculative draft model.

#### Scenario: Load options accepted
- **WHEN** `[config]` sets `load_mode = "mmap"`, `lazy_mode = "on"` and `override_tensor = ["per_layer_token_embd=CPU"]`
- **THEN** the recipe is valid and carries those options

#### Scenario: Draft model without speculative refused
- **WHEN** a recipe sets `model.draft` and `[config]` has no `speculative`
- **THEN** the recipe is invalid with an error naming `model.draft` and `config.speculative`

### Requirement: Other options are refused
In a recipe for a base type, a `[config]` or variant key outside the allowed lists SHALL make the recipe invalid, with an error naming the key and stating that recipes cannot set it. This includes `model`, `system`, `chat_template`, `mmproj_path`, `shards`, `lora`, `devices`, `main_gpu`, `tensor_split`, `n_threads`, `seed`, `log`, and `speculative.model`. A value of the wrong type for an allowed key SHALL make the recipe invalid, naming the key.

#### Scenario: System prompt refused
- **WHEN** `[config]` sets `system = "You are…"`
- **THEN** the recipe is invalid with an error naming `config.system` that says recipes cannot set it

#### Scenario: File path option refused
- **WHEN** `[config]` sets `mmproj_path = "/tmp/x.gguf"`
- **THEN** the recipe is invalid with an error naming `config.mmproj_path`

#### Scenario: Draft model path inside speculative refused
- **WHEN** `[config]` sets `speculative = { type = "mtp", model = "/tmp/draft.gguf" }`
- **THEN** the recipe is invalid with an error naming `config.speculative.model`

#### Scenario: Wrong value type refused
- **WHEN** `[config]` sets `n_ctx = "big"`
- **THEN** the recipe is invalid with an error naming `config.n_ctx`

#### Scenario: Unknown option in a base recipe refused
- **WHEN** a recipe for `llama_cpp` sets `dspark_window = 4` in `[config]`
- **THEN** the recipe is invalid with an error naming `config.dspark_window`

### Requirement: Options a build recipe may set
A recipe for `<base>+<build>` SHALL also accept `[config]` and variant keys outside the allowed lists, as options of that build. The keys named in "Other options are refused" SHALL be refused in it too. Whether a provider has such an option SHALL be decided per provider, not when the recipe is read.

#### Scenario: Build option accepted in a build recipe
- **WHEN** a recipe for `llama_cpp+club3090` sets `dspark_window = 4` in `[config]`
- **THEN** the recipe is valid and carries that option

#### Scenario: Refused option in a build recipe
- **WHEN** a recipe for `llama_cpp+club3090` sets `system = "You are…"` in `[config]`
- **THEN** the recipe is invalid with an error naming `config.system`

### Requirement: Whether a provider's build supports a recipe
A recipe, and each variant of it, SHALL be `supported` on a provider when that provider accepts every option it sets, by name and by value, and `unsupported` otherwise, with a reason naming the first option the provider does not accept. It SHALL be `unknown` while the provider's options cannot be read. Support SHALL be decided per provider, so one recipe can be supported on one provider and not on another.

#### Scenario: Recipe every build supports
- **GIVEN** providers reporting `llama_cpp` and `llama_cpp+club3090`
- **WHEN** a recipe that sets only `n_ctx = 131072` is checked on each
- **THEN** it is `supported` on both

#### Scenario: Option the build lacks
- **GIVEN** a provider reporting `llama_cpp+club3090` whose build has no option `dspark_window`
- **WHEN** a recipe for `llama_cpp+club3090` that sets `dspark_window = 4` is checked on it
- **THEN** it is `unsupported` with a reason naming `dspark_window`

#### Scenario: Value only the patched build accepts
- **GIVEN** a recipe for `llama_cpp` with `speculative = { type = "draft-dspark" }`, a value only the build `llama_cpp+club3090` accepts
- **WHEN** it is checked on a provider reporting `llama_cpp` and on one reporting `llama_cpp+club3090`
- **THEN** it is `unsupported` on the first with a reason naming `speculative.type`, and `supported` on the second

#### Scenario: Support unknown before the artifact is fetched
- **GIVEN** a recipe on a host-added provider whose artifact has not been fetched
- **WHEN** its support is read
- **THEN** it is `unknown`

### Requirement: Unknown recipe fields are refused
A key the recipe format does not define, at the top level or in `[provider]`, `[model]`, `[requires]`, a variant or a measured entry, SHALL make the recipe invalid, with an error naming the key.

#### Scenario: Unknown top-level key refused
- **WHEN** a document has `command = "llama-server …"`
- **THEN** the recipe is invalid with an error naming `command`

#### Scenario: Provider key in the model table refused
- **WHEN** a document has `model.provider = "llama_cpp"`
- **THEN** the recipe is invalid with an error naming `model.provider`

### Requirement: Recipe variants
A recipe SHALL accept `[[variant]]` entries (default none), each with `id` (same characters as the recipe id, unique in the recipe), `name` (string, 1–60 characters) and `config` (table, not empty, same allowed keys as `[config]`). A variant's options SHALL replace the recipe's options key by key; a table value such as `speculative` is replaced whole. At most one variant applies at a time.

#### Scenario: Variant replaces sampling options
- **GIVEN** `[config]` sets `temperature = 1.0` and `top_k = 20`, and variant `instruct` sets `temperature = 0.7` and `enable_thinking = false`
- **WHEN** the recipe is used with variant `instruct`
- **THEN** the effective options are `temperature = 0.7`, `top_k = 20` and `enable_thinking = false`

#### Scenario: Recipe used without a variant
- **GIVEN** the same recipe
- **WHEN** it is used without a variant
- **THEN** the effective options are `temperature = 1.0` and `top_k = 20`

#### Scenario: Duplicate variant id refused
- **WHEN** two `[[variant]]` entries have `id = "instruct"`
- **THEN** the recipe is invalid with an error naming the duplicate id

#### Scenario: Unknown variant requested
- **WHEN** a recipe is used with variant `fast` and has no such variant
- **THEN** the use fails with an error naming `fast` and listing the recipe's variant ids

### Requirement: Recipe model ids
A recipe SHALL be addressed as a model by `<provider>/recipe:<id>`, and with a variant by `<provider>/recipe:<id>@<variant>`, where `<provider>` is the name of a provider that runs the recipe. A recipe that several providers run SHALL have one model id for each. The id without a variant means the recipe's own options.

#### Scenario: Model id of a recipe
- **GIVEN** a provider named `llama_cpp` and a recipe `qwen38-27b-iq4xs`
- **WHEN** the recipe is listed as a model
- **THEN** its id is `llama_cpp/recipe:qwen38-27b-iq4xs`

#### Scenario: Model id of a variant
- **WHEN** variant `instruct` of that recipe is addressed
- **THEN** its id is `llama_cpp/recipe:qwen38-27b-iq4xs@instruct`

#### Scenario: One model id per provider
- **GIVEN** providers configured as `llama_cpp` and `fubar` that both run recipe `qwen38-27b-iq4xs`
- **WHEN** the recipe is listed as a model
- **THEN** its ids are `llama_cpp/recipe:qwen38-27b-iq4xs` and `fubar/recipe:qwen38-27b-iq4xs`

### Requirement: Machine requirements
A recipe SHALL accept a `[requires]` table (default none): `requires.vram_gb` (number above 0): memory of each GPU; `requires.gpus` (integer, 1 or more, default 1): how many such GPUs; `requires.ram_gb` (number above 0): system memory. `requires.gpus` without `requires.vram_gb` SHALL make the recipe invalid.

#### Scenario: Single-card requirement
- **WHEN** a recipe has `requires.vram_gb = 24`
- **THEN** it requires one GPU with 24 GB of memory

#### Scenario: GPU count without memory refused
- **WHEN** a recipe has `requires.gpus = 2` and no `requires.vram_gb`
- **THEN** the recipe is invalid with an error naming `requires.vram_gb`

### Requirement: Whether a recipe fits the machine
A recipe's fit SHALL be `yes`, `no` with a reason, or `unknown`. It SHALL be `unknown` without `[requires]`, or when a required figure of the machine cannot be read. It SHALL be `no` when the machine has less system memory than `requires.ram_gb`, or fewer than `requires.gpus` GPUs with `requires.vram_gb` of memory. A machine figure up to 5% below a requirement SHALL meet it. The reason SHALL name the requirement and the machine's figure.

#### Scenario: Card too small
- **GIVEN** a machine with one GPU with 16 GB of memory
- **WHEN** a recipe requires `vram_gb = 24`
- **THEN** its fit is `no` with the reason "Needs a GPU with 24 GB of memory; this machine has 16 GB"

#### Scenario: Not enough cards
- **GIVEN** a machine with one GPU with 24 GB of memory
- **WHEN** a recipe requires `gpus = 2` and `vram_gb = 24`
- **THEN** its fit is `no` with a reason naming 2 GPUs and the 1 found

#### Scenario: Nominal size meets the requirement
- **GIVEN** a machine that reports 31.3 GB of system memory
- **WHEN** a recipe requires `ram_gb = 32`
- **THEN** its fit is `yes`

#### Scenario: GPU memory cannot be read
- **GIVEN** a machine whose GPU memory cannot be read
- **WHEN** a recipe requires `vram_gb = 24`
- **THEN** its fit is `unknown`

#### Scenario: Recipe without requirements
- **WHEN** a recipe has no `[requires]` table
- **THEN** its fit is `unknown`

### Requirement: Fit on unified memory
On a machine whose GPU shares the system memory (Apple silicon), the machine SHALL count as one GPU, and a recipe SHALL need `requires.gpus × requires.vram_gb + requires.ram_gb` of system memory, counting an unset figure as 0.

#### Scenario: Mac with enough memory
- **GIVEN** an Apple silicon machine with 64 GB of memory
- **WHEN** a recipe requires `vram_gb = 24` and `ram_gb = 30`
- **THEN** its fit is `yes`

#### Scenario: Mac with too little memory
- **GIVEN** an Apple silicon machine with 16 GB of memory
- **WHEN** a recipe requires `vram_gb = 24`
- **THEN** its fit is `no` with a reason naming 24 GB and 16 GB

#### Scenario: Two-card recipe on a Mac
- **GIVEN** an Apple silicon machine with 128 GB of memory
- **WHEN** a recipe requires `gpus = 2` and `vram_gb = 24`
- **THEN** its fit is `no` with a reason naming 2 GPUs and the 1 found

### Requirement: Measured results
A recipe SHALL accept `[[measured]]` entries (default none), each with `hardware` (string, required, 1–120 characters), `date` (string `YYYY-MM-DD`, optional), `vram_mib` (integer above 0, optional), `tokens_per_second` (number above 0, optional) and `note` (string up to 300 characters, optional). Measured entries SHALL be shown with the recipe and SHALL NOT change how it runs.

#### Scenario: Measured entry is shown
- **WHEN** a recipe has a measured entry with `hardware = "1× RTX 3090"` and `vram_mib = 22290`
- **THEN** the recipe's details list that entry

#### Scenario: Measured entry without hardware refused
- **WHEN** a `[[measured]]` entry has no `hardware`
- **THEN** the recipe is invalid with an error naming `measured[0].hardware`

### Requirement: Recipe references
A recipe reference SHALL be one of:
- an `https://` URL of a recipe document;
- a link `qmt://recipe/<payload>`;
- a recipe id.

An id SHALL be looked up in the saved recipes first, then in the catalogs in their configured order. Any other text, including an `http://` URL, SHALL NOT be a reference.

#### Scenario: Id found in saved recipes first
- **GIVEN** a saved recipe and a catalog recipe both have the id `qwen4-q4`
- **WHEN** the reference `qwen4-q4` is resolved
- **THEN** the saved recipe is returned

#### Scenario: Unknown id
- **WHEN** the reference `no-such-recipe` is resolved and no saved or catalog recipe has that id
- **THEN** resolving fails with an error naming `no-such-recipe`

#### Scenario: Plain HTTP refused
- **WHEN** the text `http://example.com/r.toml` is given as a reference
- **THEN** it is refused with an error asking for an `https://` URL

### Requirement: Fetching a recipe by URL
A recipe URL SHALL be fetched over HTTPS only, following redirects only to `https://` URLs, with a 10-second limit, and the fetch SHALL stop after 32 KiB. A URL of a file page on `github.com` (`/<owner>/<repo>/blob/<ref>/<path>`) SHALL be read as that file's raw content. A failed fetch SHALL give an error naming the URL's host and the cause.

#### Scenario: Recipe fetched from a URL
- **WHEN** `https://example.com/qwen4.toml` returns a valid recipe
- **THEN** the reference resolves to that recipe, with origin `example.com`

#### Scenario: GitHub file page is read as the file
- **WHEN** the reference is `https://github.com/acme/recipes/blob/main/qwen4.toml`
- **THEN** the recipe is read from that file's raw content and its origin is `github.com/acme/recipes`

#### Scenario: Response is not a recipe
- **WHEN** the URL returns an HTML page
- **THEN** resolving fails with an error saying the content at that host is not a recipe

#### Scenario: Host does not answer in time
- **WHEN** the host does not answer within 10 seconds
- **THEN** resolving fails with an error naming the host and the time limit

### Requirement: Recipe links
A recipe link SHALL be `qmt://recipe/` followed by the recipe document encoded as unpadded base64url. Decoding a link SHALL give back the exact document it was made from. A link whose payload does not decode to a valid recipe SHALL be refused with an error saying the link is damaged or incomplete.

#### Scenario: Link round trip
- **WHEN** a link is made from a recipe document and then resolved
- **THEN** the resolved document is byte-for-byte the original

#### Scenario: Truncated link
- **WHEN** a link is cut off in the middle of its payload
- **THEN** resolving fails with an error saying the link is damaged or incomplete

### Requirement: Recipe digest
Every resolved recipe SHALL have a digest: the SHA-256 of its document bytes, as lowercase hex. Two documents that differ in any byte SHALL have different digests.

#### Scenario: Digest follows content
- **WHEN** a recipe document is changed by one character
- **THEN** its digest changes

### Requirement: Saved recipes
Saved recipes SHALL be the files `recipes/<id>.toml` in the QueryMT configuration directory (`~/.qmt` by default). Saving a recipe SHALL write its exact document under its id. A saved recipe SHALL take the place of a catalog recipe with the same id. A file there that is not a valid recipe, or whose name differs from its id, SHALL be skipped and reported with the file name and the cause.

#### Scenario: Saved recipe is found by id
- **WHEN** a recipe with id `qwen4-q4` is saved
- **THEN** the file `recipes/qwen4-q4.toml` holds its document, and the reference `qwen4-q4` resolves to it

#### Scenario: Invalid file in the folder
- **GIVEN** `recipes/broken.toml` is not a valid recipe
- **WHEN** saved recipes are read
- **THEN** the other recipes are listed, and `broken.toml` is reported with its error

#### Scenario: File name differs from id
- **GIVEN** `recipes/a.toml` holds a recipe with `id = "b"`
- **WHEN** saved recipes are read
- **THEN** that file is skipped and reported, naming both `a.toml` and `b`

### Requirement: Saving does not overwrite silently
Saving a recipe whose id is already saved with a different document SHALL be refused unless replacement is asked for explicitly. Saving a document identical to the saved one SHALL succeed and change nothing.

#### Scenario: Different recipe with a saved id
- **GIVEN** a recipe `qwen4-q4` is saved
- **WHEN** another document with `id = "qwen4-q4"` is saved without asking to replace
- **THEN** saving is refused with an error naming `qwen4-q4`, and the saved file is unchanged

#### Scenario: Same recipe saved twice
- **WHEN** the same document is saved a second time
- **THEN** saving succeeds and the file is unchanged

### Requirement: Whether a recipe's files are present
A recipe SHALL be `ready` when all its files are in the Hugging Face cache and, on a host-added provider, the pinned artifact has been fetched; it SHALL be `missing` otherwise. Its files are the model file, the projector, the shards and the draft model. For a split model file (`…-00001-of-0000N.gguf`) all parts count, unless the recipe has shards, in which case only the first part counts.

#### Scenario: All files cached
- **GIVEN** the model file and the projector of a recipe are in the cache
- **WHEN** the recipe's state is read
- **THEN** it is `ready`

#### Scenario: Projector not cached
- **GIVEN** the model file is cached and the projector is not
- **WHEN** the recipe's state is read
- **THEN** it is `missing`

#### Scenario: Later split part not cached
- **GIVEN** a recipe names `…-00001-of-00002.gguf`, has no shards, and only the first part is cached
- **WHEN** the recipe's state is read
- **THEN** it is `missing`

#### Scenario: Pinned artifact not fetched
- **GIVEN** a recipe on a host-added provider whose files are all cached and whose pinned artifact has not been fetched
- **WHEN** the recipe's state is read
- **THEN** it is `missing`

### Requirement: Which cached files a recipe covers
A recipe SHALL cover a cached model file under a provider when that provider runs and supports the recipe and the file's repository and path equal those of `model.ref`. When several recipes cover one file, the file's default recipe SHALL be chosen in this order: a recipe for the provider's exact type before one for its base; a saved recipe before a catalog recipe; fit `yes` before `unknown` before `no`; status `production` before `caveats` before `experimental`; then the lowest id.

#### Scenario: Recipe covers a cached file
- **GIVEN** the cache holds `Qwen4-35B-A3B-UD-Q4_K_XL.gguf` of `unsloth/Qwen4-35B-A3B-GGUF`
- **WHEN** a recipe has `model.ref = "hf:unsloth/Qwen4-35B-A3B-GGUF:Qwen4-35B-A3B-UD-Q4_K_XL.gguf"`
- **THEN** the recipe covers that file

#### Scenario: Other quantization is not covered
- **GIVEN** the cache holds only the `UD-Q8_K_XL` file of that repository
- **WHEN** the same recipe is matched
- **THEN** it covers no cached file

#### Scenario: Fitting recipe is the default
- **GIVEN** two catalog recipes cover one file, `a-48g` with fit `no` and `b-24g` with fit `yes`
- **WHEN** the file's default recipe is chosen
- **THEN** it is `b-24g`

#### Scenario: Saved recipe is the default
- **GIVEN** a saved `experimental` recipe and a catalog `production` recipe cover one file
- **WHEN** the file's default recipe is chosen
- **THEN** it is the saved recipe

#### Scenario: File under another engine is not covered
- **GIVEN** a cached file listed under a provider reporting `mistralrs`
- **WHEN** a recipe for `llama_cpp` names that file
- **THEN** the recipe does not cover the file under that provider

#### Scenario: Build recipe is the default on its build
- **GIVEN** a catalog recipe for `llama_cpp` and a catalog recipe for `llama_cpp+club3090` name one file
- **WHEN** the file's default recipe is chosen under a provider reporting `llama_cpp+club3090`
- **THEN** it is the recipe for `llama_cpp+club3090`

#### Scenario: Unsupported recipe does not cover
- **GIVEN** a recipe that is `unsupported` on a provider names a cached file
- **WHEN** the file's covering recipes under that provider are read
- **THEN** that recipe is not among them
