# Spec Delta

## ADDED Requirements

### Requirement: DFlash draft references resolve like sidecars
For `speculative.type` `dflash` or `dflash2`, `speculative.model` SHALL accept the same reference forms as an MTP sidecar, and SHALL be resolved and fetched the same way, at the configured `revision` when one is set. Leaving it unset is a configuration error (see `llama-cpp-speculative-decoding`), not a fallback to bundled MTP tensors.

#### Scenario: DFlash draft reference fetched like the model
- **WHEN** `speculative = { type = "dflash2", model = "hf:owner/draft-GGUF:dflash2/draft-Q8_0.gguf" }` and `revision = "29b3d2c3"` are configured
- **THEN** exactly `dflash2/draft-Q8_0.gguf` is fetched from `owner/draft-GGUF` at `29b3d2c3`, and no tag resolution request is sent
