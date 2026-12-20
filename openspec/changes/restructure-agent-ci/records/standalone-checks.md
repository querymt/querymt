# Standalone checks: old against new

Old: the `sa` lines of `scripts/ci-agent-affected.sh` (base `8f9b443da`). New: `areas.agent.packages.<package>.checks` of `scripts/ci-areas.json`.

Old checks: 30; every one is in the new file with the same group: True.

## Old checks

| Package | Group | Check | In `ci-areas.json` |
|---|---|---|---|
| `querymt-agent-protocol-types` | lower | `-p querymt-agent-protocol-types --no-default-features` | yes |
| `querymt-agent-protocol-types` | lower | `-p querymt-agent-protocol-types --features test-support` | yes |
| `querymt-agent-protocol-types` | lower | `-p querymt-agent-protocol-types --target wasm32-unknown-unknown` | yes |
| `querymt-agent-core` | lower | `-p querymt-agent-core --no-default-features` | yes |
| `querymt-agent-core` | lower | `-p querymt-agent-core --features test-support` | yes |
| `querymt-agent-index` | lower | `-p querymt-agent-index --no-default-features` | yes |
| `querymt-agent-knowledge` | lower | `-p querymt-agent-knowledge --no-default-features` | yes |
| `querymt-agent-sqlite` | lower | `-p querymt-agent-sqlite --no-default-features` | yes |
| `querymt-agent-sqlite` | lower | `-p querymt-agent-sqlite --features test-support` | yes |
| `querymt-agent-services` | lower | `-p querymt-agent-services --no-default-features` | yes |
| `querymt-agent-services` | lower | `-p querymt-agent-services --features test-support` | yes |
| `querymt-agent-config` | lower | `-p querymt-agent-config` | yes |
| `querymt-agent-kernel` | upper | `-p querymt-agent-kernel --no-default-features` | yes |
| `querymt-agent-kernel` | upper | `-p querymt-agent-kernel --features test-support` | yes |
| `querymt-agent-providers` | upper | `-p querymt-agent-providers --no-default-features` | yes |
| `querymt-agent-providers` | upper | `-p querymt-agent-providers --features oauth,plugin-loaders,test-support` | yes |
| `querymt-agent-mesh` | upper | `-p querymt-agent-mesh` | yes |
| `querymt-agent-mesh` | upper | `-p querymt-agent-mesh --features test-support` | yes |
| `querymt-agent-scheduler` | upper | `-p querymt-agent-scheduler` | yes |
| `querymt-agent-hooks` | upper | `-p querymt-agent-hooks` | yes |
| `querymt-agent-worktree` | upper | `-p querymt-agent-worktree` | yes |
| `querymt-agent-delegation` | upper | `-p querymt-agent-delegation` | yes |
| `querymt-agent-delegation` | upper | `-p querymt-agent-delegation --features test-support` | yes |
| `querymt-agent-acp` | upper | `-p querymt-agent-acp` | yes |
| `querymt-agent-middleware` | upper | `-p querymt-agent-middleware` | yes |
| `querymt-agent-skills` | upper | `-p querymt-agent-skills` | yes |
| `querymt-agent-skills` | upper | `-p querymt-agent-skills --features test-support` | yes |
| `querymt-agent-dotagents` | upper | `-p querymt-agent-dotagents` | yes |
| `querymt-agent-dotagents` | upper | `-p querymt-agent-dotagents --features test-support` | yes |
| `querymt-agent` | upper | `-p querymt-agent --lib --no-default-features` | yes |

## New checks (not in the old script)

| Package | Group | Check |
|---|---|---|
| `querymt-agent-session-core` | lower | `-p querymt-agent-session-core --no-default-features` |
| `querymt-agent-session-core` | lower | `-p querymt-agent-session-core --features test-support` |
| `querymt-recipes` | lower | `-p querymt-recipes --no-default-features` |
| `querymt-recipes` | lower | `-p querymt-recipes --features test-support` |
