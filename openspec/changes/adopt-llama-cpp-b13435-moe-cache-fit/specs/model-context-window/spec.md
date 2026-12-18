# Spec Delta

## ADDED Requirements

### Requirement: llama.cpp fit counts shared compute buffers of a linked MTP draft once
Generation creates the bundled-MTP draft context linked to its target context. When a model with bundled MTP speculative decoding is fitted, the fit SHALL measure the draft as such a linked context: on devices where llama.cpp can share the compute buffers of the two contexts it SHALL count the larger of the two once, and where it cannot it SHALL count both.

#### Scenario: Linked draft compute buffers are counted once
- **WHEN** a model with bundled MTP tensors is configured with `speculative = { type = "mtp" }` and is fitted
- **THEN** the fit measures the MTP draft context as one that is linked to the target context and shares the target model's weights

#### Scenario: Fitted context with MTP is not smaller than before
- **WHEN** a model with bundled MTP tensors and no `n_ctx` is fitted on a device where the two contexts share their compute buffers
- **THEN** the fitted context size is greater than or equal to the size fitted when both compute buffers are counted
