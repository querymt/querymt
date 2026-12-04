# Spec Delta

## MODIFIED Requirements

### Requirement: LoRA adapter option
The llama-cpp provider SHALL accept `lora` (in `[providers.config]` or `[agent.parameters]`): an array of tables with `path` (string, required) and `scale` (float, default `1.0`, any finite value, negative allowed). `path` SHALL accept a local GGUF path or a Hugging Face `<repo>:<selector>` ref. Omitting `lora` or setting `lora = []` SHALL load no adapter. Other keys in an entry SHALL be rejected.

#### Scenario: Lora omitted keeps the base model
- **WHEN** a provider config has no `lora` key
- **THEN** the config parses, no adapter is loaded and generation uses the base model only

#### Scenario: Adapter scale defaults to one
- **WHEN** `lora = [{ path = "/models/style.gguf" }]` is configured
- **THEN** the adapter is applied with scale `1.0`

#### Scenario: Unknown adapter key rejected
- **WHEN** an entry of `lora` contains a key other than `path` or `scale`, for example `weight = 0.5`
- **THEN** parsing the provider config fails with an error that names the unknown key

## ADDED Requirements

### Requirement: Adapter Hugging Face selectors
In a Hugging Face adapter ref `<repo>:<selector>`, a selector ending in `.gguf` SHALL name the adapter file. Any other selector SHALL name the file `<repo name without a trailing -GGUF>-<selector>.gguf` at the repository root. An adapter selector SHALL NOT be resolved as a quantization tag by Hugging Face, unlike a `model` selector.

#### Scenario: Adapter selector names a file by convention
- **WHEN** `lora = [{ path = "owner/style-GGUF:shakespeare" }]` is configured
- **THEN** the adapter file requested from `owner/style-GGUF` is `style-shakespeare.gguf`, and no quantization tag request is sent to Hugging Face
