## ADDED Requirements

### Requirement: Explicit vLLM recipe use
`qmt recipes list` and `show` SHALL identify the snapshot repository or standalone GGUF and provider type without fetching model data. `pull` and `--recipe` SHALL use the same revision and cache checks. A ready recipe SHALL run from its cached directory or file without contacting the Hub. Selection SHALL follow the configured provider's factory type, not its name, and preserve explicit overrides. No automatic matching of bare repositories is required.

#### Scenario: List show and pull both model forms
- **WHEN** a user lists, inspects and pulls a format 1 `vllm_cpp` recipe for each form
- **THEN** the snapshot is shown by repository and revision rather than an empty file, the GGUF by its path, both with the correct factory; missing files are obtained once and a second pull needs no Hub request

#### Scenario: Named provider runs a ready variant
- **WHEN** an explicitly named alias of `vllm_cpp` runs a ready recipe variant with a sampling flag overriding the variant
- **THEN** the cached model and the flag reach the provider without network access even with inherited Hub settings, and a mismatched factory is refused

#### Scenario: Named llama provider is unchanged
- **WHEN** a user runs an existing llama.cpp recipe with a named provider or encounters a missing provider, unsupported option or model conflict
- **THEN** the effective options, selection, precedence and exact diagnostic text match the previous behavior
