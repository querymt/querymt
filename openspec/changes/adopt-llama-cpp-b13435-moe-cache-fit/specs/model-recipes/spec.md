# Spec Delta

## ADDED Requirements

### Requirement: MoE cache fit option a recipe may set
`[config]` and a variant's `config` SHALL also accept the load option `moe_cache_fit` (boolean), with the `llama_cpp` provider's type and meaning. A value of another type SHALL make the recipe invalid, with an error naming the key. A provider whose build does not have the option SHALL report the recipe as unsupported, naming `moe_cache_fit`.

#### Scenario: MoE cache fit accepted in a recipe
- **WHEN** `[config]` sets `moe_cache_fit = true`
- **THEN** the recipe is valid and its options carry `moe_cache_fit = true`

#### Scenario: MoE cache fit of the wrong type refused
- **WHEN** `[config]` sets `moe_cache_fit = "auto"`
- **THEN** the recipe is invalid with an error naming `config.moe_cache_fit`

#### Scenario: MoE cache fit in a variant
- **WHEN** a variant's `config` sets `moe_cache_fit = false` and `[config]` sets `moe_cache_fit = true`
- **THEN** the recipe is valid, and the options of that variant carry `moe_cache_fit = false`

#### Scenario: Provider build without the option
- **WHEN** a recipe sets `moe_cache_fit = true` and a provider's option schema has no `moe_cache_fit`
- **THEN** the recipe is unsupported on that provider, with a reason naming `moe_cache_fit`
