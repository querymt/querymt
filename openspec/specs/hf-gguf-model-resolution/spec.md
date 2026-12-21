# hf-gguf-model-resolution Specification

## Purpose

Defines how the llama-cpp provider turns a Hugging Face GGUF model reference into local model files: the reference forms it accepts, how a quantization tag is resolved by Hugging Face, how split models are fetched, how a resolved tag keeps working without network, which errors resolution reports, and how cached models are listed.

## Requirements

### Requirement: Model reference forms
The llama-cpp provider SHALL accept in `model` (string, required) and `speculative.model` (string, optional, unset uses bundled MTP tensors), in `[providers.config]` or `[agent.parameters]`: a local GGUF path; an explicit file `<owner>/<repo>:<path>.gguf` or `hf:<owner>/<repo>:<path>`, where `<path>` may contain folders; or a tag `<owner>/<repo>:<tag>`. A tag SHALL contain only letters, digits, `.`, `_` and `-`. Any other value SHALL fail provider configuration.

#### Scenario: Explicit file in a subfolder is fetched as named
- **WHEN** `model = "unsloth/Qwen4-35B-A3B-GGUF:Q8_0/Qwen4-35B-A3B-Q8_0.gguf"` is configured and that file exists in the repository
- **THEN** exactly that file is fetched and loaded, and no tag resolution request is sent

#### Scenario: Selector that is neither a file nor a tag is rejected
- **WHEN** `model = "owner/repo-GGUF:some folder/Q4"` is configured
- **THEN** provider configuration fails with an error stating that the selector must be a `.gguf` file path or a quantization tag, and no network request is sent

#### Scenario: Repository without a selector is rejected
- **WHEN** `model = "unsloth/Qwen4-35B-A3B-GGUF"` is configured
- **THEN** provider configuration fails with an error asking for `<repo>:<selector>`, and no network request is sent

### Requirement: Quantization tags are resolved by Hugging Face
For a tag reference the provider SHALL ask Hugging Face which GGUF file the tag names, with `GET <endpoint>/v2/<owner>/<repo>/manifests/<tag>`, and SHALL use the file path in the answer's `ggufFile.rfilename` unchanged. `<endpoint>` SHALL be `HF_ENDPOINT`, default `https://huggingface.co`. The request SHALL carry a `User-Agent` containing `llama-cpp` and, when a Hugging Face token is configured, `Authorization: Bearer <token>`. The provider SHALL NOT derive a file name from the repository name.

#### Scenario: Tag resolves to a file in a subfolder
- **WHEN** `model = "unsloth/Qwen4-35B-A3B-GGUF:UD-Q5_K_M"` is configured and Hugging Face answers with `ggufFile.rfilename = "UD-Q5_K_M/Qwen4-35B-A3B-UD-Q5_K_M-00001-of-00002.gguf"`
- **THEN** the model is fetched from `UD-Q5_K_M/` in that repository, and no file named `Qwen4-35B-A3B-UD-Q5_K_M.gguf` is requested at the repository root

#### Scenario: Tag request identifies a llama.cpp client and carries the token
- **WHEN** a tag is resolved while `HF_TOKEN=hf_abc` is set
- **THEN** the request path is `/v2/<owner>/<repo>/manifests/<tag>`, its `User-Agent` contains `llama-cpp` and its `Authorization` header is `Bearer hf_abc`

#### Scenario: Tag request goes to the configured endpoint
- **WHEN** a tag is resolved while `HF_ENDPOINT=https://hf.example.test` is set
- **THEN** the request is sent to `https://hf.example.test/v2/<owner>/<repo>/manifests/<tag>`

#### Scenario: Hugging Face's choice is used for a partial tag
- **WHEN** `model = "unsloth/Qwen4-35B-A3B-GGUF:Q4_K_XL"` is configured and Hugging Face answers with a file under `UD-Q4_K_XL/`
- **THEN** that file is used, without an error or a prompt about other candidates

#### Scenario: Sidecar tag resolves like the model tag
- **WHEN** `speculative.model = "owner/draft-GGUF:Q8_0"` is configured
- **THEN** the sidecar file is the one Hugging Face names for `Q8_0` in `owner/draft-GGUF`

### Requirement: Split models are fetched whole
When the file of a resolved tag or of an explicit reference is named `<name>-<i>-of-<n>.gguf` with five-digit `<i>` and `<n>`, the provider SHALL fetch all `<n>` parts `<name>-00001-of-<n>.gguf` to `<name>-<n>-of-<n>.gguf` from the same folder at one repository commit, and SHALL load the model from the first part, unless `shards` is set. A file without that suffix SHALL be fetched alone. A part that cannot be fetched SHALL fail the load with an error naming that part.

#### Scenario: Resolved split model fetches every part
- **WHEN** a tag resolves to `UD-Q5_K_M/Qwen4-35B-A3B-UD-Q5_K_M-00001-of-00002.gguf`
- **THEN** both `…-00001-of-00002.gguf` and `…-00002-of-00002.gguf` are fetched from `UD-Q5_K_M/` at the same commit, both end up in one local folder, and the model is loaded from the first part

#### Scenario: Explicit reference to a later part loads the whole model
- **WHEN** `model = "hf:owner/repo-GGUF:Q8_0/model-Q8_0-00002-of-00003.gguf"` is configured
- **THEN** parts 1, 2 and 3 are fetched and the model is loaded from `Q8_0/model-Q8_0-00001-of-00003.gguf`

#### Scenario: Single-file model fetches one file
- **WHEN** a tag resolves to `Qwen2.5-Coder-32B-Instruct-Q6_K.gguf`
- **THEN** only that file is fetched and the model is loaded from it

#### Scenario: Missing part fails the load
- **WHEN** a split model has three parts by name and the repository does not contain the third
- **THEN** provider configuration fails with an error naming the third part's path, and no model is loaded

### Requirement: Resolved tags work without network
The provider SHALL remember, per repository and tag, the files and commit of the last successful tag resolution (the commit is absent only for a single file whose commit could not be learned), and SHALL replace that record on every later successful resolution. When the resolution request gets no HTTP response, or Hugging Face answers it with status 200 and a body that cannot be read (cut off or timed out), the provider SHALL use the remembered files and commit. A request that Hugging Face answers with an error status SHALL NOT fall back to the remembered record, whether or not its body can be read.

#### Scenario: Remembered tag loads without network
- **WHEN** a tag was resolved and its model fetched earlier, and the same tag is configured while Hugging Face cannot be reached
- **THEN** the model loads from the local Hugging Face cache, from the same files as before, without an error

#### Scenario: Cut-off answer uses the remembered answer
- **WHEN** a tag has a remembered answer and Hugging Face answers the resolution request with status 200 but the body is cut off before it is complete
- **THEN** the remembered files and commit are used, without an error

#### Scenario: Unresolved tag without network fails
- **WHEN** a tag that was never resolved on this machine is configured while Hugging Face cannot be reached
- **THEN** provider configuration fails with an error stating that Hugging Face could not be reached and that this tag has not been resolved before

#### Scenario: Rejected tag ignores the remembered answer
- **WHEN** a tag has a remembered answer and Hugging Face now answers the resolution request with status 400
- **THEN** provider configuration fails with the tag error, and the remembered files are not used

#### Scenario: Newer answer replaces the remembered one
- **WHEN** a tag resolved to file A earlier and Hugging Face now names file B for it
- **THEN** file B is used, and a later load without network also uses file B

### Requirement: Rejected tags report the repository's files
A tag Hugging Face rejects (status 400) SHALL fail provider configuration with an error that names the repository and tag, includes Hugging Face's message, lists the repository's GGUF files (a split model once, as its first part) when they can be listed, and points to the explicit file form.

#### Scenario: Unknown tag lists the available files
- **WHEN** `model = "unsloth/Qwen4-35B-A3B-GGUF:NOPE_9"` is configured and Hugging Face answers 400 with `The specified tag is not a valid quantization scheme`
- **THEN** provider configuration fails with an error containing the repository, `NOPE_9`, Hugging Face's message, the repository's `.gguf` paths with each split model listed once as its `-00001-of-` part, and the hint `<repo>:<path>.gguf`

#### Scenario: Unknown tag still reports when the listing fails
- **WHEN** Hugging Face answers 400 for a tag and the repository's files cannot be listed
- **THEN** provider configuration fails with an error containing the repository, the tag and Hugging Face's message, without a file list

### Requirement: Inaccessible repositories and empty answers are reported
A tag request answered with status 401 or 404 SHALL fail provider configuration with an error stating that the repository does not exist or needs access, naming `HF_TOKEN`. An answer with status 200 and no `ggufFile.rfilename` SHALL fail with an error stating that Hugging Face named no GGUF file for the tag.

#### Scenario: Missing or private repository names the token
- **WHEN** `model = "nope/does-not-exist-GGUF:Q4_K_M"` is configured and Hugging Face answers 401
- **THEN** provider configuration fails with an error stating that the repository does not exist or needs access, and naming `HF_TOKEN`

#### Scenario: Answer without a GGUF file is an error
- **WHEN** Hugging Face answers a tag request with status 200 and a body that has no `ggufFile.rfilename`
- **THEN** provider configuration fails with an error stating that Hugging Face named no GGUF file for the tag

### Requirement: Cached models in subfolders and split models are listed
The cached GGUF models offered for `llama_cpp` and `mistralrs` providers SHALL include GGUF files in subfolders of cached Hugging Face repositories. An entry's model id SHALL be `hf:<owner>/<repo>:<path>` with the repository-relative path, and its label the file name. A split model SHALL appear once, as its first part; later parts SHALL NOT appear. Family and quantization SHALL be reported from the file name without the part suffix.

#### Scenario: Cached model in a subfolder is listed by its path
- **WHEN** the Hugging Face cache holds `Q8_0/Qwen4-35B-A3B-Q8_0.gguf` for `unsloth/Qwen4-35B-A3B-GGUF`
- **THEN** the cached models contain an entry with model id `hf:unsloth/Qwen4-35B-A3B-GGUF:Q8_0/Qwen4-35B-A3B-Q8_0.gguf` and label `Qwen4-35B-A3B-Q8_0.gguf`

#### Scenario: Cached split model is listed once
- **WHEN** the Hugging Face cache holds `UD-Q5_K_M/Qwen4-35B-A3B-UD-Q5_K_M-00001-of-00002.gguf` and `…-00002-of-00002.gguf`
- **THEN** the cached models contain one entry for them, with the model id of the first part, and no entry for the second part

#### Scenario: Split model reports its quantization
- **WHEN** the cached file is `Qwen4-35B-A3B-UD-Q5_K_M-00001-of-00002.gguf`
- **THEN** its entry reports quantization `Q5_K_M` and family `Qwen4-35B-A3B-UD`

### Requirement: Shards limit the split parts fetched for a model
When the llama-cpp provider has a non-empty `shards`, it SHALL fetch only the first part of a split `model`, located as in "Split models are fetched whole" from the same folder and commit. Every other file it loads SHALL come from `shards`. A first part that cannot be fetched SHALL fail the load with an error naming that part.

#### Scenario: Shards replace the later split parts
- **WHEN** a tag resolves to `UD-Q4_K_XL/Qwen4-35B-A3B-UD-Q4_K_XL-00001-of-00002.gguf` and `shards` names `engram/Qwen4-35B-A3B-engram-Q8_0.gguf_file` from the same repository
- **THEN** only `…-00001-of-00002.gguf` and the engram file are fetched, and `…-00002-of-00002.gguf` is not fetched

#### Scenario: Shards with a reference to a later part fetch the first part
- **WHEN** `model = "hf:owner/repo-GGUF:Q8_0/model-Q8_0-00002-of-00003.gguf"` and a non-empty `shards` are configured
- **THEN** only `Q8_0/model-Q8_0-00001-of-00003.gguf` is fetched for `model`, and the model is loaded from it followed by the shards

### Requirement: DFlash draft references resolve like sidecars
For `speculative.type` `dflash` or `dflash2`, `speculative.model` SHALL accept the same reference forms as an MTP sidecar, and SHALL be resolved and fetched the same way, at the configured `revision` when one is set. Leaving it unset is a configuration error (see `llama-cpp-speculative-decoding`), not a fallback to bundled MTP tensors.

#### Scenario: DFlash draft reference fetched like the model
- **WHEN** `speculative = { type = "dflash2", model = "hf:owner/draft-GGUF:dflash2/draft-Q8_0.gguf" }` and `revision = "29b3d2c3"` are configured
- **THEN** exactly `dflash2/draft-Q8_0.gguf` is fetched from `owner/draft-GGUF` at `29b3d2c3`, and no tag resolution request is sent
