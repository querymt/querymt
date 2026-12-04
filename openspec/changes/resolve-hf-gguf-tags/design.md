# Design

## Context

See proposal.md for the motivation. The code this change builds on:

- `crates/provider-common/src/lib.rs` `parse_model_ref` turns `<repo>:<selector>` into `ModelRef::Hf(HfModelRef { repo, file })`. For a selector that does not end in `.gguf`, `file` comes from `infer_gguf_filename`: `<repo name without -GGUF>-<selector>.gguf`. Nothing consults Hugging Face.
- `crates/providers/llama-cpp/src/provider.rs` `LlamaCppProvider::resolve_model_path` downloads that one file with `download_hf_file_sync` for `model` and for `speculative.model`. `check_model_ref` validates the reference without network before anything is downloaded.
- `crates/providers/llama-cpp/src/lora.rs` `locate`, `crates/providers/llama-cpp/src/multimodal.rs` `MultimodalContext::resolve_mmproj_path` and `crates/providers/mrs/src/model.rs` `gguf_spec_from_config` use the same `HfModelRef.file`.
- `crates/provider-common/src/lib.rs` `list_cached_hf_gguf_models` reads only the top level of each cached snapshot. `crates/agent-runtime/src/model_registry.rs` `fetch_cached_gguf_models` turns the result into `ModelEntry` values with id `hf:<repo>:<filename>`.
- `hf-hub` 1.0 (workspace dependency, features `blocking`, `rustls-tls`) does the downloads. Its `download_file` returns a cached file without network when the revision is a commit hash, and falls back to the cache on a transient error (`hf-hub` `repository/download.rs`). It has no public raw request and no public token accessor.
- llama.cpp loads a split model from its first part when the parts follow `<name>-%05d-of-%05d.gguf` and sit in one folder (`llama.h`, `llama_model_load_from_file`).

Checked against Hugging Face while planning, for `unsloth/Qwen4-35B-A3B-GGUF`:

- `GET /v2/<repo>/manifests/UD-Q5_K_M` with a user agent containing `llama-cpp` answers 200 with `ggufFile.rfilename = "UD-Q5_K_M/Qwen4-35B-A3B-UD-Q5_K_M-00001-of-00002.gguf"`. The match on the user agent is a substring match: `qmt-llama-cpp/0.1` gets the same answer. Without it the answer is an Ollama manifest, or an error for a repository with only split files.
- `Q4_K_XL` answers with the `UD-Q4_K_XL` file. `NOPE_9` and `MTP` answer 400 with `The specified tag is not a valid quantization scheme`. An unknown repository answers 401. `latest` answers with the BF16 file (three parts).
- `bartowski/Qwen2.5-Coder-32B-Instruct-GGUF:Q6_K` answers with the same root-level file the current guess produces.

Constraint: the provider's load path already makes blocking Hugging Face calls (`download_hf_file_sync`, `discover_mmproj_in_hf_repo`), so a blocking HTTP call is safe in the same place and nowhere else.

## Goals / Non-Goals

**Goals:**

- No file name is derived from a repository name for `model` and `speculative.model` of the llama-cpp provider.
- The only logic we own is mechanical: read one JSON field, expand a part suffix, remember an answer.
- One place (`querymt-provider-common`) does resolution, so `resolve_model_path` shrinks to a call.
- Every spec scenario is testable without a download and without live network.

**Non-Goals:**

- Matching tags against a repository listing, or porting llama.cpp's `find_best_model` rules.
- Exposing `common_download_get_hf_plan` from `llama-cpp-sys-2`. Its helpers are `static`, and calling it would link llama.cpp's HTTP and TLS client into a library that has none today.
- Moving `list_cached_hf_gguf_models` to `hf-hub`'s `scan_cache`, or honouring `HF_HOME` there. It keeps its own walk and its `~/.cache/huggingface/hub` root.
- Changing how LoRA adapters, `mmproj_path` or the `mistralrs` provider resolve a reference.

## Decisions

### 1. Hugging Face resolves the tag; we do not match

`GET <endpoint>/v2/<owner>/<repo>/manifests/<tag>` with `User-Agent: qmt-llama-cpp/<crate version>`, `Accept: application/json` and, when a token is found, `Authorization: Bearer <token>`. The answer's `ggufFile.rfilename` is the first file of the model.

Alternatives considered:

- *List the repository tree and match the tag ourselves* (what the llama.cpp vendored in `llama-cpp-sys-2` does). Rejected: it makes the matching rule ours to maintain and to keep in step with llama.cpp. The user chose Hugging Face's pick over a client-side ambiguity error.
- *Expose llama.cpp's downloader from the `querymt/llama-cpp-rs` fork.* Rejected for the reasons under Non-Goals, and because it would not serve `querymt-provider-common` callers outside the llama-cpp provider.

### 2. `HfModelRef` carries the selector, not a guess

```rust
pub enum HfSelector { File(String), Tag(String) }
pub struct HfModelRef { pub repo: String, pub selector: HfSelector }
```

`parse_model_ref` stays pure and offline: a selector ending in `.gguf`, and everything after `hf:<repo>:`, is `File`; anything else is `Tag`. The `file` field and `impl From<&HfModelRef> for HfFileRef` are removed, so every caller that downloaded a guessed name stops compiling and has to choose:

- `HfModelRef::conventional_file_ref(&self) -> HfFileRef`: `File` as is, `Tag` through `infer_gguf_filename`. Used by `lora.rs` `locate`, `multimodal.rs` `resolve_mmproj_path` and `mrs` `gguf_spec_from_config`, which keep today's behaviour.
- `resolve_hf_model` (decision 3), used by the llama-cpp provider for `model` and `speculative.model`.

Tag validation (`[A-Za-z0-9._-]+`) is a separate public check called by `check_model_ref` and by the resolver, not by `parse_model_ref`, so adapter and `mistralrs` selectors are not newly rejected. It keeps the tag safe to put in a URL path and in a file name.

Alternative: keep `file` and add `tag: Option<String>`. Smaller diff, but the guessed name stays one field access away from the model path. Rejected.

### 3. Resolution and download are two small steps in a new module

New module `crates/provider-common/src/hf_gguf.rs`, re-exported from `lib.rs`:

```rust
pub struct HfModelFiles { pub repo: String, pub revision: Option<String>, pub files: Vec<String> } // files[0] is loaded
pub fn split_parts(path: &str) -> Vec<String>;
pub fn resolve_hf_model(model: &HfModelRef) -> Result<HfModelFiles, ModelRefError>;
pub fn download_hf_model_sync(files: &HfModelFiles, progress: impl Fn(&str) -> ProgressCallback) -> Result<PathBuf, ModelRefError>;
```

```mermaid
flowchart TD
    A[HfModelRef] --> B{selector}
    B -- File --> E[split_parts]
    B -- Tag --> C[GET /v2/repo/manifests/tag]
    C -- 200 with ggufFile --> E
    C -- 400 --> X1[error: HF message + GGUF files of the repo]
    C -- 401 / 404 --> X2[error: repo missing or needs access, HF_TOKEN]
    C -- no HTTP response --> R{remembered answer?}
    R -- yes --> D[download parts]
    R -- no --> X3[error: unreachable and never resolved]
    E --> P{more than one part, or resolved from a tag?}
    P -- no --> D
    P -- yes --> I[repo info: commit + file list]
    I -- a part is not listed --> X4[error naming the part]
    I -- ok with a commit --> D
    I -- fails or has no commit --> R2{remembered revision for these files?}
    R2 -- yes --> D
    R2 -- no, one file --> D
    R2 -- no, split --> X5[error: parts cannot be pinned to one commit]
    D --> F[path of first part]
```

- `split_parts` is the whole split logic: a name ending `-NNNNN-of-MMMMM.gguf` yields the `MMMMM` sibling names in order, anything else yields itself. No listing is needed to know the parts.
- The seams for tests are internal: the resolver core takes the endpoint, the token and the record directory as arguments and a small `RepoLookup` trait (commit and GGUF file list of a repository) whose production implementation is one `hf-hub` `info()` call. `download_hf_model_sync` is a thin wrapper over a core that takes the per-file fetch as a closure. The HTTP request itself is exercised in tests against a one-shot `std::net::TcpListener`, so the path, the user agent and the token header are asserted on the real request without a mock crate.
- The public functions read the endpoint from `HF_ENDPOINT` (default `https://huggingface.co`) and the token in `hf-hub`'s order: none when `HF_HUB_DISABLE_IMPLICIT_TOKEN` is set, else `HF_TOKEN`, the file named by `HF_TOKEN_PATH`, then `$HF_HOME/token` with `hf_hub`'s `hf_home()` default. `hf-hub` keeps its own resolver private, hence the copy.

### 4. Split models are pinned to one commit; tags are pinned when possible

For more than one part, one `info()` call gives the commit `sha` and the repository's files. The parts are checked against that list before anything is downloaded, so a missing part fails before a multi-gigabyte download starts. Each part is then fetched with the existing `download_hf_file_sync` and `HfFileRef::with_revision(sha)`, which puts all parts under one `snapshots/<sha>/…` folder, where llama.cpp finds them from the first part. Parts download one after another; each file already downloads with Xet concurrency.

When the `info()` call fails or reports no commit, a split model is downloaded only with a commit already known: the `revision` of a remembered answer for the same tag and the same files (decision 5). Without one the load fails with `ModelRefError::Download` instead of fetching parts that may come from different commits. As a consequence, a split model named by an explicit `<repo>:<file>.gguf` reference has no remembered answer and does not load while Hugging Face is unreachable, even when its parts are cached.

A single file resolved from a tag makes the same `info()` call, best effort: its commit, else the remembered one, pins the download and is recorded; when neither is known it is fetched unpinned and recorded with `revision: null`. A single file named by an explicit reference makes no `info()` call and is not pinned, as today.

Alternative: `snapshot_download` with `allow_patterns`. Rejected: its patterns are globs, file names would need escaping, and it bypasses the progress handling in `download_hf_file_sync`.

### 5. Remembered answers are plain files, used only when the request gets no response

`<dirs::cache_dir()>/querymt/hf-gguf-tags/<owner>--<repo>/<tag>.json` holding `{ "files": [...], "revision": "<sha>" | null }` (`revision` is the commit decision 4 pinned the files to; `null` only for a single file whose commit could not be learned), written to a temporary file and renamed after a successful resolution. `<cache>/querymt` is the directory `crates/querymt/src/plugin/host/mod.rs` `PluginRegistry::from_config` already uses. A write failure is logged and does not fail the load.

The record is read only when the manifest request fails without an HTTP status (connect, DNS, timeout; 10 s connect and 30 s total), or when a 200 answer's body cannot be read (cut off or timed out), which carries no answer either. With a recorded `revision`, `hf-hub` returns the cached files without any request; a split model's record always has one. A single-file record with `revision: null` is fetched at the default revision, relying on `hf-hub`'s fallback to the cache on a transient error, and is not pinned. A 4xx or 5xx answer never falls back, so a tag that Hugging Face stopped serving is reported instead of silently loading an old file. There is no database and no migration: a missing or unreadable record means "never resolved".

Alternative: find the model in the cached snapshot by matching the tag when offline. Rejected: it reintroduces client-side matching.

### 6. Errors

- 400: `ModelRefError::Invalid` with repository, tag, Hugging Face's `error` text, the repository's `.gguf` paths from one `info()` call (split models collapsed to their first part with the same helper the cached list uses; omitted when the call fails) and the hint `<repo>:<path>.gguf`.
- 401, 404: `ModelRefError::Invalid` stating that the repository does not exist or needs access, naming `HF_TOKEN`.
- 200 without `ggufFile.rfilename`, or any other status: `ModelRefError::Download` naming the status.
- No response and no record, a split model whose commit is neither looked up nor remembered, and a missing part: `ModelRefError::Download`.

`LlamaCppProvider::map_model_ref_error` already maps `Invalid` to `LLMError::InvalidRequest` and `Download` to `LLMError::ProviderError`. A successful resolution logs `Resolved <repo>:<tag> to <path> (<n> parts)` at info level, so Hugging Face's pick is visible.

### 7. Cached-model list

`list_cached_hf_gguf_models` becomes a wrapper over `list_cached_gguf_models_in(root)` so a test can point it at a temporary cache. The walk under each snapshot becomes recursive. `CachedGgufModel.filename` holds the repository-relative path with `/` separators. A file whose name is a part other than the first is skipped; a first part reports the summed size and newest modification time of the parts present. `parse_gguf_metadata` works on the file name with folder and part suffix removed. `fetch_cached_gguf_models` in `crates/agent-runtime/src/model_registry.rs` keeps `canonical_id_from_hf(repo, path)` as the id and uses the file name as the label. `hf:<repo>:<path>` already parses, because `parse_model_ref` splits an `hf:` reference at the first `:`.

### 8. Dependencies and builds

- `querymt-provider-common` gains crate-local `reqwest = { version = "0.13", default-features = false, features = ["blocking", "json", "rustls"] }`: the version `hf-hub` 1.0 already resolves to (`0.13.5` in `Cargo.lock`) and the TLS feature `hf-hub`'s `rustls-tls` enables, so no second `reqwest` or TLS stack is built. `serde` (derive) and `serde_json` come from the workspace. `tempfile` is a dev-dependency. Nothing is feature-gated; the crate has no features.
- `wasm32-wasip1` provider plugins do not depend on `querymt-provider-common`. Its users are `qmt-llama-cpp` and `qmt-mrs` (both default to `native`), `querymt-agent-runtime`, `querymt-agent` and `querymt-cli`. `querymt-agent-py` and `querymt-mobile-ffi` get `reqwest`'s `blocking` feature through `querymt-agent-runtime`; `reqwest` 0.13 is already in their closure through `hf-hub`.
- `querymt-provider-common` is in `cargo hakari`'s `traversal-excludes`, but `querymt-agent-runtime` depends on it, so the new `reqwest` feature can change `crates/workspace-hack`. `cargo hakari generate` and `cargo hakari manage-deps` are part of the tasks.

### 9. Provider wiring

In `crates/providers/llama-cpp/src/provider.rs`, the `ModelRef::Hf` arm of `resolve_model_path` becomes `resolve_hf_model` followed by `download_hf_model_sync` with `terminal_progress` labels of the form `<file name> (<i>/<n>)`. `check_model_ref` also validates a tag. `resolve_model_path` takes the Hugging Face fetch as an argument (`impl Fn(&HfModelRef) -> Result<PathBuf, ModelRefError>`), and both call sites for `model` and `speculative.model` pass the same production closure, so a test can show that a sidecar reference reaches the same resolver without network. The model cache key keeps using the returned path, now the first part. `model_hf_repo` in `LlamaCppProvider::new` and `new_with_cache` reads `HfModelRef.repo` and is unaffected.

## Risks / Trade-offs

- [The manifest endpoint is not a documented contract; the llama.cpp vendored in the fork no longer calls it] → Explicit file references never use it. Models already resolved keep loading from the remembered answer when the request gets no response. A changed answer shape fails with a clear error instead of a wrong file. If Hugging Face retires the endpoint, decision 1's first alternative can replace the request without touching callers.
- [Hugging Face's pick for a partial tag can surprise, for example `Q4_K_XL` loading the `UD-Q4_K_XL` file] → The pick is logged at info level with the resolved path.
- [**BREAKING**: a selector that is not a quantization tag and matched the guessed name stops working in `model` and `speculative.model`] → The error lists the repository's files and the explicit form. CHANGELOG entry under Breaking.
- [A mirror set through `HF_ENDPOINT` may not serve `/v2/…/manifests`] → Tags fail with the status in the error; explicit file references work.
- [`mistralrs` now lists cached models in subfolders and gets the first part of a split model as its file; whether mistral.rs loads those is not verified] → Root-level entries behave as before. Recorded as an open question; no `mistralrs` behaviour is specified by this change beyond the list.
- [A remembered answer can be older than the repository] → It is used only without a response from Hugging Face. It is pinned to the commit it was resolved at, so the parts stay consistent; only a single file whose commit could not be learned is recorded unpinned, and loads whatever `hf-hub` has cached for the default revision.
- [A cached split model named by an explicit file reference does not load offline] → Its commit is known only from `info()`, and remembered answers exist only for tags. Using the tag form gives offline loading through the remembered answer.
- [A 400 costs a second request for the file list] → Only on the failure path.

## Migration Plan

No data migration. Users whose `model` or `speculative.model` selector is not a quantization tag switch to `<repo>:<file>.gguf`. Rollback is reverting the change; the remembered-answer files under `<cache>/querymt/hf-gguf-tags/` are ignored by older builds and can be deleted.

## Open Questions

- Should `mistralrs` adopt the resolver and pass every part to mistral.rs? Deferred until someone needs it; it needs a check of how mistral.rs handles subfolder paths and split GGUF files.
