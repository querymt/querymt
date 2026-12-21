# Spec Delta

## MODIFIED Requirements

### Requirement: llama.cpp speculative type spelling
`speculative.type` SHALL accept llama.cpp's `--spec-type` spellings with the same meaning as the provider's own names: `draft-mtp` for `mtp`, `draft-dflash` for `dflash` and `draft-dflash2` for `dflash2`. The draft depth (llama.cpp `--spec-draft-n-max`) SHALL remain `speculative.n_max`.

#### Scenario: draft-mtp spelling selects MTP
- **WHEN** `speculative = { type = "draft-mtp", n_max = 2 }` is configured
- **THEN** the configuration is read as `speculative = { type = "mtp", n_max = 2 }`

#### Scenario: draft-dflash2 spelling selects DFlash2
- **WHEN** `speculative = { type = "draft-dflash2", model = "/models/draft.gguf", n_max = 8 }` is configured
- **THEN** the configuration is read as `speculative = { type = "dflash2", model = "/models/draft.gguf", n_max = 8 }`
