# Reads outside a package's directory

Scan of every `include_str!`, `include_bytes!`, `include!`, `#[path]` and `CARGO_MANIFEST_DIR` join (also the `format!("{}/../x", env!("CARGO_MANIFEST_DIR"))` form) in the `.rs` files under every workspace package of `crates/` (sources, tests, examples, benches, build scripts), on `8f9b443da` plus this change's edits. The scan is `scan_reads` of `scripts/ci-changes.py`; `scripts/test_ci_changes.py` repeats it against `scripts/ci-areas.json` (the reads completeness test). The scan found 51 reads that leave their package's directory; 42 need an entry (rule of design D2: the reader is in an area or is a dependency of a package in an area, and the target is in no package the reader depends on), and the 14 `reads` globs of `scripts/ci-areas.json` cover them.

Skipped on purpose, because they resolve to the repository root or to `target/` and no file glob can express them:

- `crates/agent/build.rs` (`manifest_dir.join("../..")`, feature `dashboard` only; `test-gpui.yml`'s `dashboard-embed` job keeps its own path list for it, `areas.gpui.dashboard_embed_paths`).
- `crates/agent-skills/src/catalog.rs:731` (`join("../..")`, an `#[ignore]`d measurement against this repository).
- `crates/querymt-gpui/src/film/mod.rs:49` (`../../target/film`, an output directory).

| Read | Kind | Target | Reader | Decision |
|---|---|---|---|---|
| `crates/qmacp/src/commands.rs:2143` | include_str | `skills/qmacp/cli.md` | `qmacp` | entry `skills/qmacp/**` |
| `crates/qmacp/src/main.rs:724` | include_str | `skills/qmacp/connecting.md` | `qmacp` | entry `skills/qmacp/**` |
| `crates/qmacp/src/main.rs:784` | include_str | `skills/qmacp/raw.md` | `qmacp` | entry `skills/qmacp/**` |
| `crates/qmacp/src/main.rs:802` | include_str | `skills/qmacp/extensions.md` | `qmacp` | entry `skills/qmacp/**` |
| `crates/qmacp/src/main.rs:829` | include_str | `skills/qmacp/transports.md` | `qmacp` | entry `skills/qmacp/**` |
| `crates/qmacp/src/main.rs:847` | include_str | `skills/qmacp/inbound.md` | `qmacp` | entry `skills/qmacp/**` |
| `crates/providers/anthropic/src/tests/auth.rs:10` | include_str | `crates/agent/examples/prompts/default_system.txt` | `qmt-anthropic` | entry `crates/agent/examples/**` |
| `crates/providers/llama-cpp/src/config.rs:1100` | include_str | `docs/docs/core/available-providers.md` | `qmt-llama-cpp` | none: reader is in no area and no dependency of a package in one |
| `crates/providers/llama-cpp/src/config.rs:1256` | include_str | `docs/docs/core/available-providers.md` | `qmt-llama-cpp` | none: reader is in no area and no dependency of a package in one |
| `crates/providers/llama-cpp/src/config.rs:1280` | include_str | `docs/docs/core/available-providers.md` | `qmt-llama-cpp` | none: reader is in no area and no dependency of a package in one |
| `crates/providers/llama-cpp/src/config.rs:1306` | include_str | `docs/docs/core/available-providers.md` | `qmt-llama-cpp` | none: reader is in no area and no dependency of a package in one |
| `crates/providers/llama-cpp/src/config.rs:1318` | include_str | `docs/docs/core/available-providers.md` | `qmt-llama-cpp` | none: reader is in no area and no dependency of a package in one |
| `crates/providers/llama-cpp/src/config.rs:1799` | include_str | `docs/docs/core/available-providers.md` | `qmt-llama-cpp` | none: reader is in no area and no dependency of a package in one |
| `crates/querymt/src/plugin/host/config.rs:214` | CARGO_MANIFEST_DIR | `providers.example.toml` | `querymt` | entry `providers.example.toml` |
| `crates/agent/tests/it/capabilities_golden.rs:21` | CARGO_MANIFEST_DIR | `crates/agent-kernel/tests/fixtures/capabilities` | `querymt-agent` | none: `querymt-agent` depends on `querymt-agent-kernel` |
| `crates/agent-config/src/config/tests.rs:1605` | include_str | `crates/agent/examples/confs/oauth_mcp.toml` | `querymt-agent-config` | entry `crates/agent/examples/**` |
| `crates/agent-config/src/config/tests.rs:1632` | include_str | `crates/agent/examples/confs/single_coder.toml` | `querymt-agent-config` | entry `crates/agent/examples/**` |
| `crates/agent-config/src/config/tests.rs:1636` | include_str | `crates/agent/examples/confs/coder_agent.toml` | `querymt-agent-config` | entry `crates/agent/examples/**` |
| `crates/agent-config/src/config/tests.rs:1644` | include_str | `crates/agent/examples/confs/coder_delegate.toml` | `querymt-agent-config` | entry `crates/agent/examples/**` |
| `crates/agent-config/src/config/tests.rs:1920` | CARGO_MANIFEST_DIR | `crates/agent/examples/confs` | `querymt-agent-config` | entry `crates/agent/examples/**` |
| `crates/agent-config/src/config/tests.rs:1988` | include_str | `docs/docs/agent/agent_modes.md` | `querymt-agent-config` | entry `docs/docs/agent/**` |
| `crates/agent-config/src/config/tests.rs:2000` | include_str | `docs/docs/agent/configuration.md` | `querymt-agent-config` | entry `docs/docs/agent/**` |
| `crates/agent-config/src/config/tests.rs:2099` | include_str | `docs/docs/agent/configuration.md` | `querymt-agent-config` | entry `docs/docs/agent/**` |
| `crates/agent-config/src/config/tests.rs:2524` | CARGO_MANIFEST_DIR | `docs/docs/agent/configuration.md` | `querymt-agent-config` | entry `docs/docs/agent/**` |
| `crates/agent-config/src/config/tests.rs:2558` | include_str | `docs/docs/agent/mesh.md` | `querymt-agent-config` | entry `docs/docs/agent/**` |
| `crates/agent-config/src/config/tests.rs:2880` | include_str | `docs/docs/agent/configuration.md` | `querymt-agent-config` | entry `docs/docs/agent/**` |
| `crates/agent-config/src/config/tests.rs:2935` | include_str | `docs/docs/agent/configuration.md` | `querymt-agent-config` | entry `docs/docs/agent/**` |
| `crates/agent-config/src/config/tests.rs:2993` | include_str | `docs/docs/agent/configuration.md` | `querymt-agent-config` | entry `docs/docs/agent/**` |
| `crates/agent-config/src/config/tests.rs:3428` | CARGO_MANIFEST_DIR | `demos/clips/adhoc-agents/venue-scout.toml` | `querymt-agent-config` | entry `demos/clips/**` |
| `crates/agent-delegation/src/roster_ext_tests.rs:390` | include_str | `docs/docs/agent/delegation.md` | `querymt-agent-delegation` | entry `docs/docs/agent/**` |
| `crates/agent-kernel/src/agent/dispatch_coverage_tests.rs:84` | CARGO_MANIFEST_DIR | `crates/agent-services/src` | `querymt-agent-kernel` | none: `querymt-agent-kernel` depends on `querymt-agent-services` |
| `crates/agent-kernel/src/agent/dispatch_coverage_tests.rs:86` | CARGO_MANIFEST_DIR | `crates/agent/src` | `querymt-agent-kernel` | entry `crates/agent/src/**` |
| `crates/agent-kernel/src/agent/dispatch_coverage_tests.rs:88` | CARGO_MANIFEST_DIR | `crates/agent-delegation/src` | `querymt-agent-kernel` | entry `crates/agent-delegation/src/**` |
| `crates/agent-kernel/src/agent/dispatch_coverage_tests.rs:125` | include_str | `crates/agent-delegation/src/summarizer.rs` | `querymt-agent-kernel` | entry `crates/agent-delegation/src/**` |
| `crates/agent-kernel/src/agent/execution/tool_calls.rs:4691` | include_str | `crates/agent-services/src/tools/testdata/baseline_failures.json` | `querymt-agent-kernel` | none: `querymt-agent-kernel` depends on `querymt-agent-services` |
| `crates/agent-kernel/src/agent/execution/transitions.rs:4012` | CARGO_MANIFEST_DIR | `crates/providers/anthropic/tests/fixtures` | `querymt-agent-kernel` | entry `crates/providers/anthropic/tests/fixtures/**` |
| `crates/agent-middleware/src/config_example_tests.rs:13` | include_str | `crates/agent/examples/confs/output_limit_recovery.toml` | `querymt-agent-middleware` | entry `crates/agent/examples/**` |
| `crates/agent-middleware/src/limits.rs:308` | include_str | `docs/docs/agent/middleware.md` | `querymt-agent-middleware` | entry `docs/docs/agent/**` |
| `crates/agent-services/src/accounting/retention_tests.rs:456` | include_str | `docs/docs/agent/event-ordering.md` | `querymt-agent-services` | entry `docs/docs/agent/**` |
| `crates/agent-services/src/accounting/snapshot.rs:260` | include_str | `docs/docs/agent/api_reference.md` | `querymt-agent-services` | entry `docs/docs/agent/**` |
| `crates/agent-services/src/tools/validation.rs:523` | include_str | `scripts/testdata/new_format_failures.tsv` | `querymt-agent-services` | entry `scripts/testdata/**` |
| `crates/querymt-gpui/build.rs:13` | #[path] | `crates/querymt-utils/build_support/version.rs` | `querymt-gpui` | entry `crates/querymt-utils/build_support/**` |
| `crates/querymt-gpui/src/main.rs:752` | include_str | `.github/workflows/build.yml` | `querymt-gpui` | entry `.github/workflows/build.yml` |
| `crates/querymt-gpui/src/film/scene.rs:1628` | CARGO_MANIFEST_DIR | `demos/clips` | `querymt-gpui` | entry `demos/clips/**` |
| `crates/provider-common/src/lib.rs:1122` | CARGO_MANIFEST_DIR | `docs/docs/core/available-providers.md` | `querymt-provider-common` | entry `docs/docs/core/available-providers.md` |
| `crates/recipes/src/catalog.rs:25` | include_str | `recipes/catalog.json` | `querymt-recipes` | entry `recipes/**` |
| `crates/recipes/src/catalog.rs:950` | CARGO_MANIFEST_DIR | `recipes` | `querymt-recipes` | entry `recipes/**` |
| `crates/recipes/src/lib.rs:17` | include_str | `docs/docs/core/recipes.md` | `querymt-recipes` | entry `docs/docs/core/recipes.md` |
| `crates/recipes/src/lib.rs:58` | include_str | `docs/docs/core/recipes.md` | `querymt-recipes` | entry `docs/docs/core/recipes.md` |
| `crates/querymt-remote/src/provider_protocol.rs:498` | CARGO_MANIFEST_DIR | `crates/providers/anthropic/tests/fixtures/structured_tool_turn.json` | `querymt-remote` | entry `crates/providers/anthropic/tests/fixtures/**` |
| `crates/querymt-remote/src/provider_stream_router.rs:1073` | CARGO_MANIFEST_DIR | `crates/providers/anthropic/tests/fixtures/structured_tool_turn.json` | `querymt-remote` | entry `crates/providers/anthropic/tests/fixtures/**` |

## The reads the D2 table names

Each is in the table above with an entry: `crates/agent/examples/**` (config, middleware), `crates/agent/src/**` and `crates/agent-delegation/src/**` (kernel), `docs/docs/agent/**` (config, delegation, middleware), `scripts/testdata/**` (services), `recipes/**` and `docs/docs/core/recipes.md` (recipes), `demos/clips/**` (config, gpui), `.github/workflows/build.yml` and `crates/querymt-utils/build_support/**` (gpui), `skills/qmacp/**` (qmacp), `providers.example.toml` (querymt).

## What the scan adds to the D2 table

- `crates/agent/examples/**` is also read by `qmt-anthropic` (`providers/anthropic/src/tests/auth.rs:10`, the default system prompt).
- `docs/docs/agent/**` is also read by `querymt-agent-services` (`accounting/retention_tests.rs:456`, `accounting/snapshot.rs:260`).
- `crates/providers/anthropic/tests/fixtures/**` is read by `querymt-agent-kernel` (`agent/execution/transitions.rs:4012`) and `querymt-remote` (`provider_protocol.rs:498`, `provider_stream_router.rs:1073`); neither depends on `qmt-anthropic`.
- `docs/docs/core/available-providers.md` is read by `querymt-provider-common` (`lib.rs:1122`), a dependency of `querymt-agent-providers`. `qmt-llama-cpp` reads the same page six times, but it is in no area and no dependency of a package in one, so it has no entry.

## Packages the old `F_*` inputs marked, for which no reader was found

- `F_AGENT_READ` (`crates/agent/{src,examples}`) marked `config kernel hooks agent`. Readers found: config (examples), kernel (`crates/agent/src`), middleware (examples, not marked before), qmt-anthropic (examples). **No reader found for `querymt-agent-hooks`** (its tests read its own `src/schema`) **and `querymt-agent`** (it reads its own directory and `crates/agent-kernel/tests/fixtures`, which it depends on).
- `F_DOCS` (`docs/docs/agent/**`, `scripts/testdata/**`) marked `services config kernel delegation skills dotagents agent`. Readers found: services, config, delegation, middleware (not marked before). **No reader found for `querymt-agent-kernel`, `querymt-agent-skills`, `querymt-agent-dotagents` and `querymt-agent`.**
- `F_CORPUS` (`.qmt/**`, `crates/*/knowledge/**`, `openspec/specs/**`) marked `agent` only so that the knowledge check ran. **No package reads those files**; the corpus is the `knowledge` area (design D4).
