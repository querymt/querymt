# Spec Delta

## MODIFIED Requirements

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

## ADDED Requirements

### Requirement: Shards limit the split parts fetched for a model
When the llama-cpp provider has a non-empty `shards`, it SHALL fetch only the first part of a split `model`, located as in "Split models are fetched whole" from the same folder and commit. Every other file it loads SHALL come from `shards`. A first part that cannot be fetched SHALL fail the load with an error naming that part.

#### Scenario: Shards replace the later split parts
- **WHEN** a tag resolves to `UD-Q4_K_XL/Qwen4-35B-A3B-UD-Q4_K_XL-00001-of-00002.gguf` and `shards` names `engram/Qwen4-35B-A3B-engram-Q8_0.gguf_file` from the same repository
- **THEN** only `…-00001-of-00002.gguf` and the engram file are fetched, and `…-00002-of-00002.gguf` is not fetched

#### Scenario: Shards with a reference to a later part fetch the first part
- **WHEN** `model = "hf:owner/repo-GGUF:Q8_0/model-Q8_0-00002-of-00003.gguf"` and a non-empty `shards` are configured
- **THEN** only `Q8_0/model-Q8_0-00001-of-00003.gguf` is fetched for `model`, and the model is loaded from it followed by the shards
