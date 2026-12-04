# Proposal

## Why

The llama-cpp provider turns a Hugging Face reference such as `unsloth/Qwen4-35B-A3B-GGUF:UD-Q5_K_M` into a file name by guessing: `<repo name without -GGUF>-<selector>.gguf` at the repository root. That guess is wrong for repositories that keep each quantization in its own folder and for models split into several parts, so the load fails with `Entry not found` although the model exists:

```
UD-Q5_K_M/Qwen4-35B-A3B-UD-Q5_K_M-00001-of-00002.gguf
UD-Q5_K_M/Qwen4-35B-A3B-UD-Q5_K_M-00002-of-00002.gguf
```

Hugging Face already answers "which file is this quantization tag" for llama.cpp clients, and returns the right file for this repository. Using that answer removes the guess instead of replacing it with matching rules of our own.

## What Changes

- **BREAKING** The llama-cpp provider resolves a quantization tag in `model` and `speculative.model` (`<owner>/<repo>:<tag>`) by asking Hugging Face which GGUF file the tag names, instead of building a file name. Hugging Face's choice is final: a tag that only partly names a quantization (`Q4_K_XL` in a repository that only has `UD-Q4_K_XL`) resolves to the file Hugging Face picks. A selector that is not a quantization tag and worked only because the guessed name happened to exist now fails; the explicit file form keeps working.
- A model split into parts (`…-00001-of-00002.gguf`) is fetched completely, at one repository commit, and loaded from its first part. This applies to a resolved tag and to an explicit file reference that names any part.
- Explicit file references may name a file in a subfolder (`<owner>/<repo>:UD-Q5_K_M/<file>.gguf`, `hf:<owner>/<repo>:<path>`). They do not contact the tag resolver.
- A tag that resolved once keeps working without network: the answer is remembered on disk and reused when Hugging Face cannot be reached.
- A tag Hugging Face rejects fails with an error that carries Hugging Face's message and lists the GGUF files the repository has. A repository that does not exist or needs access fails with an error that says so and names `HF_TOKEN`.
- The cached-model list offered for `llama_cpp` and `mistralrs` providers includes GGUF files in subfolders of the Hugging Face cache and shows a split model once, so a model downloaded through this change can be selected again.
- Docs (`docs/docs/core/available-providers.md`) describe the three reference forms, and `CHANGELOG.md` gets an Unreleased entry under Breaking.

## Non-goals

- LoRA adapter references (`lora[].path`) and `mmproj_path` keep their current resolution. Their selectors are not quantization tags, and Hugging Face rejects those.
- The `mistralrs` provider keeps resolving `<repo>:<selector>` by the conventional file name. It only sees the cached-model list change.
- Automatic mmproj discovery is unchanged. The projector Hugging Face pairs with a tag is not used.
- No default tag: `<owner>/<repo>` without a selector stays rejected by the llama-cpp provider. Hugging Face's `latest` picks the largest file in some repositories.
- No client-side matching of tags against a repository listing, and no hard error for a tag that could name more than one file. Hugging Face decides.
- No binding to llama.cpp's own downloader in `llama-cpp-sys-2`.
- No new config keys.

## Capabilities

### New Capabilities

- `hf-gguf-model-resolution`: how a Hugging Face GGUF model reference becomes local files for the llama-cpp provider: reference forms, quantization tags resolved by Hugging Face, split models, reuse without network, resolution errors, and how cached models are listed.

### Modified Capabilities

- `llama-cpp-lora-adapters`: the `LoRA adapter option` requirement says an adapter `path` is "resolved like `model`". That stops being true, so the phrase is dropped and a new requirement states the adapter selector rule itself. Adapter behaviour does not change.

## Impact

- `querymt-provider-common` (`crates/provider-common`): tag resolver, split-part expansion, remembered answers, grouped and recursive cached-model listing. **BREAKING** public Rust API: `HfModelRef` no longer has a `file` field (it carries the selector as an explicit file or a tag); `CachedGgufModel::filename` becomes the repository-relative path; new public functions for resolving and downloading a model. New crate-local dependencies: `reqwest` 0.13 (already in the lockfile through `hf-hub`) with `blocking`, plus `serde` and `serde_json` from the workspace. The crate is excluded from `cargo hakari`, and is not built for `wasm32-wasip1`.
- `qmt-llama-cpp` (`crates/providers/llama-cpp`, features `native`/`api`): `model` and `speculative.model` use the resolver. `lora.rs` and `multimodal.rs` are adjusted to the new `HfModelRef` shape without changing behaviour. **BREAKING** config behaviour: the meaning of a non-`.gguf` selector in `model` and `speculative.model`.
- `qmt-mrs` (`crates/providers/mrs`): adjusted to the new `HfModelRef` shape, same behaviour.
- `querymt-agent-runtime` (`crates/agent-runtime`, `model_registry.rs`): cached entries use the repository-relative path as id and the file name as label. No feature flag changes. No ACP, typeshare or session DB change: `ModelEntry` keeps its shape, only the `model`/`id` strings of cached entries in subfolders are new.
- `querymt-gpui`: no change. The model picker shows the same entry shape.
- Network: one extra small request to `huggingface.co/v2/<repo>/manifests/<tag>` per model load with a tag, and one repository lookup for a split model. The request identifies itself with a user agent containing `llama-cpp`, which is what makes Hugging Face answer with the GGUF file. This endpoint is the one llama.cpp clients used for `-hf <repo>:<tag>`; Hugging Face's llama.cpp documentation describes the tag form but not the endpoint, so it is an undocumented contract. Explicit file references do not depend on it.
- Disk: remembered answers under the user cache directory (`<cache>/querymt/hf-gguf-tags/`), a few hundred bytes per repository and tag.
