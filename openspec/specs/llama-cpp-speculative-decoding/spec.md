# llama-cpp-speculative-decoding Specification

## Purpose

Defines how the `llama_cpp` provider decodes speculatively: which speculative types it accepts and what draft model each needs, how long its drafts are, how drafts are verified, and which requests use a drafter.

## Requirements

### Requirement: Speculative types
`speculative.type` (string, required in a `speculative` table; in `[providers.config]` or `[agent.parameters]` of a `llama_cpp` provider) SHALL accept:
- `mtp` / `draft-mtp`;
- `dflash` / `draft-dflash`: any DFlash-family draft, run with the driver its head selects;
- `dflash2` / `draft-dflash2`: a DFlash2 draft only.

Any other value SHALL fail provider configuration with an error naming `speculative.type`.

#### Scenario: dflash type accepted
- **WHEN** `speculative = { type = "draft-dflash", model = "/models/dflash.gguf" }` is configured
- **THEN** the configuration is read as `speculative = { type = "dflash", model = "/models/dflash.gguf" }`

#### Scenario: dflash2 type accepted
- **WHEN** `speculative = { type = "draft-dflash2", model = "/models/dflash2.gguf" }` is configured
- **THEN** the configuration is read as `speculative = { type = "dflash2", model = "/models/dflash2.gguf" }`

#### Scenario: Unknown speculative type rejected
- **WHEN** `speculative = { type = "eagle3", model = "/models/d.gguf" }` is configured
- **THEN** provider configuration fails with an error naming `speculative.type`

### Requirement: DFlash types need a draft model
With `speculative.type` `dflash` or `dflash2`, `speculative.model` SHALL be set. A configuration without it SHALL fail before any model is loaded or fetched, with an error that names `speculative.model` and says that DFlash drafts are separate GGUF files.

#### Scenario: DFlash without a draft model rejected
- **WHEN** `speculative = { type = "dflash2" }` is configured
- **THEN** provider configuration fails with an error naming `speculative.model`, and no model is loaded or fetched

### Requirement: Draft model must match the speculative type
Before generating, a speculative request SHALL fail with an invalid-request error, and SHALL generate no token, when:
- `type = "dflash"` and the draft is not a DFlash-family draft;
- `type = "dflash2"` and the draft is not a DFlash2 draft;
- the draft's vocabulary is incompatible with the target (type, BOS/EOS, or size).

The error SHALL name the requested type and the draft type found.

#### Scenario: Non-DFlash draft rejected
- **WHEN** a request runs on a provider with `speculative = { type = "dflash", model = <a GGUF that is not a DFlash draft> }`
- **THEN** the request fails with an invalid-request error naming `dflash` and the found draft type `none`, and no output token is produced

#### Scenario: DFlash draft for dflash2 rejected
- **WHEN** a request runs with `type = "dflash2"` and a draft whose head is plain DFlash
- **THEN** the request fails with an invalid-request error naming `dflash2` and the found draft type `dflash`

#### Scenario: dflash runs a DFlash2 draft
- **WHEN** a request runs with `type = "dflash"` and a DFlash2 draft
- **THEN** the reply is generated with speculative decoding, and the debug summary names the `dflash2` driver

### Requirement: Draft length per type
`speculative.n_max` (unsigned integer, tokens per step) SHALL default to 3 for `mtp`, and to the DFlash draft's trained block size minus one (llama.cpp's limit) for `dflash` and `dflash2`. A DFlash value above that limit SHALL be clamped to it, with one info log line naming both values. A value of 0, or `n_min > n_max`, SHALL fail configuration as today.

#### Scenario: DFlash draft length defaults to the block
- **GIVEN** a DFlash draft trained with a block size of 16
- **WHEN** `speculative = { type = "dflash", model = <that draft> }` is configured without `n_max`
- **THEN** each step drafts at most 15 tokens

#### Scenario: Large DFlash draft length clamped
- **GIVEN** a DFlash draft trained with a block size of 16
- **WHEN** `speculative.n_max = 64` is configured
- **THEN** each step drafts at most 15 tokens, and an info line states that `n_max` 64 was clamped to 15

#### Scenario: MTP draft length default kept
- **WHEN** `speculative = { type = "mtp" }` is configured without `n_max`
- **THEN** each step drafts at most 3 tokens

### Requirement: DFlash draft is a sidecar
A DFlash draft SHALL be loaded and placed like an MTP sidecar:
- on one device chosen by `speculative.main_gpu`, with `speculative.n_gpu_layers`;
- without the target's LoRA adapter or MoE cache;
- it skips the memory fit and the MoE cache fit, with the existing sidecar message.

The target model SHALL NOT be loaded with its bundled MTP tensors for a DFlash type.

#### Scenario: DFlash sidecar skips the fit
- **WHEN** a model is configured with `speculative = { type = "dflash2", model = "/models/draft.gguf" }` and no `n_ctx`
- **THEN** no fit runs at load, and the warning for a missing context size names the configured speculative sidecar as the reason

#### Scenario: DFlash target loads without MTP tensors
- **WHEN** a model with bundled MTP tensors is configured with `speculative = { type = "dflash", model = "/models/draft.gguf" }`
- **THEN** the target is loaded without its MTP layers

### Requirement: Probabilistic drafting option
`speculative.probabilistic` (boolean, default `false`) SHALL make drafters that can sample (MTP, DFlash2) sample their drafts at the request's temperature and seed. The provider SHALL then verify each draft by rejection sampling against the target's distribution. A non-boolean value SHALL fail configuration with an error naming `speculative.probabilistic`.

#### Scenario: Probabilistic drafting off by default
- **WHEN** `speculative = { type = "mtp" }` is configured
- **THEN** drafts are verified by sample-and-match

#### Scenario: Non-boolean probabilistic rejected
- **WHEN** `speculative = { type = "mtp", probabilistic = "yes" }` is configured
- **THEN** provider configuration fails with an error naming `speculative.probabilistic`

### Requirement: Probabilistic verification keeps the target's output
Verification SHALL accept each drafted token with probability `min(1, p/q)`. Here `p` is the target's distribution after the request's sampler chain and `q` is the drafter's. On the first rejection it SHALL emit a token sampled from the normalised `max(0, p − q)`. Sample-and-match SHALL be used at temperature 0, under a tool grammar or `json_schema`, and for drafters that do not sample.

#### Scenario: Greedy request ignores probabilistic drafting
- **WHEN** a request with `temperature = 0` runs on a provider with `speculative = { type = "mtp", probabilistic = true }`
- **THEN** its output equals the output of the same request with `probabilistic = false`

#### Scenario: Grammar-constrained request verifies by match
- **WHEN** a tool-call request with a tool grammar runs with `probabilistic = true`
- **THEN** every emitted token is accepted by the grammar, and drafts are verified by sample-and-match

#### Scenario: Sampled request accepts drafts by rejection
- **WHEN** a request with `temperature = 0.8` runs on a provider with `speculative = { type = "mtp", probabilistic = true }`
- **THEN** the reply is generated, the debug summary reports drafted and accepted counts with `verify = rejection`, and accepted is at most drafted

### Requirement: Speculative decoding for requests with media
A request with images or audio SHALL use speculative decoding when `speculative` is configured: the drafter receives the media embeddings the target decoded, as well as the text. Such a request SHALL run in a context pair of its own and report `cache_read = 0`. If the drafter cannot take the media, the request SHALL fail with a provider error.

#### Scenario: Image request decodes speculatively
- **WHEN** a request with one image runs on a vision model with bundled MTP tensors and `speculative = { type = "mtp" }`
- **THEN** the reply is generated with speculative decoding (the debug summary reports at least one round), its usage reports `cache_read = 0`, and no "disabled for multimodal requests" warning is logged

#### Scenario: Media request does not keep its pair
- **WHEN** a text request follows an image request on the same speculative provider
- **THEN** the text request reports `cache_read = 0` for the image request's prompt
