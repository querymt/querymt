# Sibling workflows: old `paths:` against the new plan

Method: for each path of the `pull_request` `paths:` list of each of the nine sibling workflows (read from `git show HEAD:.github/workflows/<file>`), take the tracked files it matches, one per owning package, and run `scripts/ci-changes.py plan` for that file alone on `pull_request` (`plan()` called directly, as in the unit tests; `lint`, `knowledge` and `extended` left out). `Runs` is the area of the workflow whose list it is. `Also selected` are the other areas the new plan runs for the same path: each is named, none is a loss. `Not selected` is an area the old list selected and the new plan does not.

| Workflow (area) | Old path | Files tried | Runs | Also selected by the new plan | Not selected now |
|---|---|---|---|---|---|
| test-gpui (gpui) | `crates/querymt-gpui/**` | 1 | yes | none | none |
| test-gpui (gpui) | `crates/agent-session-core/**` | 1 | yes | agent | none |
| test-gpui (gpui) | `crates/agent-protocol-types/**` | 1 | yes | agent, python | none |
| test-gpui (gpui) | `crates/querymt/**` | 1 | yes | agent, querymt, remote, support, providers, python, native-abi | none |
| test-gpui (gpui) | `.config/nextest.toml` | 1 | yes | agent, qmacp, querymt, remote, support, providers, python, nix | none |
| test-gpui (gpui) | `.cargo/**` | 1 | yes | agent, qmacp, querymt, remote, support, providers, python, nix | none |
| test-gpui (gpui) | `rust-toolchain.toml` | 1 | yes | agent, qmacp, querymt, remote, support, providers, python, nix | none |
| test-gpui (gpui) | `Cargo.toml` | 1 | yes | agent, qmacp, querymt, remote, support, providers, python, nix | none |
| test-gpui (gpui) | `Cargo.lock` | 1 | yes | agent, qmacp, querymt, remote, support, providers, python, nix | none |
| test-gpui (gpui) | `.github/actions/rust-setup/**` | 1 | yes | agent, qmacp, querymt, remote, support, providers, python, nix, native-abi | none |
| test-gpui (gpui) | `.github/workflows/test-gpui.yml` | 1 | yes | none | none |
| test-gpui (gpui) | `crates/agent/build.rs` | 1 | yes | agent, python | none |
| test-gpui (gpui) | `crates/agent/build_support/**` | 1 | yes | agent, python | none |
| test-gpui (gpui) | `crates/agent/dashboard-placeholder/**` | 1 | yes | agent, python | none |
| test-gpui (gpui) | `crates/agent/Cargo.toml` | 1 | yes | agent, python | none |
| test-gpui (gpui) | `crates/agent/src/server.rs` | 1 | yes | agent, python | none |
| test-gpui (gpui) | `crates/agent/src/acp/websocket.rs` | 1 | yes | agent, python | none |
| test-qmacp (qmacp) | `crates/qmacp/**` | 1 | yes | none | none |
| test-qmacp (qmacp) | `crates/qmcp/**` | 1 | yes | none | none |
| test-qmacp (qmacp) | `.config/nextest.toml` | 1 | yes | agent, gpui, querymt, remote, support, providers, python, nix | none |
| test-qmacp (qmacp) | `.cargo/**` | 1 | yes | agent, gpui, querymt, remote, support, providers, python, nix | none |
| test-qmacp (qmacp) | `rust-toolchain.toml` | 1 | yes | agent, gpui, querymt, remote, support, providers, python, nix | none |
| test-qmacp (qmacp) | `Cargo.toml` | 1 | yes | agent, gpui, querymt, remote, support, providers, python, nix | none |
| test-qmacp (qmacp) | `Cargo.lock` | 1 | yes | agent, gpui, querymt, remote, support, providers, python, nix | none |
| test-qmacp (qmacp) | `.github/actions/rust-setup/**` | 1 | yes | agent, gpui, querymt, remote, support, providers, python, nix, native-abi | none |
| test-qmacp (qmacp) | `.github/workflows/test-qmacp.yml` | 1 | yes | none | none |
| test-querymt (querymt) | `crates/querymt/**` | 1 | yes | agent, gpui, remote, support, providers, python, native-abi | none |
| test-querymt (querymt) | `crates/provider-common/**` | 1 | no | agent, support, python | 1 of 1 files |
| test-querymt (querymt) | `Cargo.toml` | 1 | yes | agent, gpui, qmacp, remote, support, providers, python, nix | none |
| test-querymt (querymt) | `Cargo.lock` | 1 | yes | agent, gpui, qmacp, remote, support, providers, python, nix | none |
| test-querymt (querymt) | `.github/actions/rust-setup/**` | 1 | yes | agent, gpui, qmacp, remote, support, providers, python, nix, native-abi | none |
| test-querymt (querymt) | `.github/workflows/test-querymt.yml` | 1 | yes | none | none |
| test-querymt-remote (remote) | `crates/querymt-remote/**` | 1 | yes | agent, python | none |
| test-querymt-remote (remote) | `crates/querymt/**` | 1 | yes | agent, gpui, querymt, support, providers, python, native-abi | none |
| test-querymt-remote (remote) | `crates/querymt-utils/**` | 1 | yes | agent, qmacp, support, python | none |
| test-querymt-remote (remote) | `crates/provider-common/**` | 1 | no | agent, support, python | 1 of 1 files |
| test-querymt-remote (remote) | `Cargo.toml` | 1 | yes | agent, gpui, qmacp, querymt, support, providers, python, nix | none |
| test-querymt-remote (remote) | `Cargo.lock` | 1 | yes | agent, gpui, qmacp, querymt, support, providers, python, nix | none |
| test-querymt-remote (remote) | `.config/nextest.toml` | 1 | yes | agent, gpui, qmacp, querymt, support, providers, python, nix | none |
| test-querymt-remote (remote) | `.github/actions/rust-setup/**` | 1 | yes | agent, gpui, qmacp, querymt, support, providers, python, nix, native-abi | none |
| test-querymt-remote (remote) | `.github/workflows/test-querymt-remote.yml` | 1 | yes | none | none |
| test-support-crates (support) | `crates/querymt-utils/**` | 1 | yes | agent, qmacp, remote, python | none |
| test-support-crates (support) | `crates/service-client/**` | 1 | yes | none | none |
| test-support-crates (support) | `crates/cli/**` | 1 | yes | none | none |
| test-support-crates (support) | `crates/querymt/**` | 1 | yes | agent, gpui, querymt, remote, providers, python, native-abi | none |
| test-support-crates (support) | `crates/provider-common/**` | 1 | yes | agent, python | none |
| test-support-crates (support) | `crates/workspace-hack/**` | 1 | yes | agent, qmacp, remote, python | none |
| test-support-crates (support) | `.config/nextest.toml` | 1 | yes | agent, gpui, qmacp, querymt, remote, providers, python, nix | none |
| test-support-crates (support) | `.cargo/**` | 1 | yes | agent, gpui, qmacp, querymt, remote, providers, python, nix | none |
| test-support-crates (support) | `rust-toolchain.toml` | 1 | yes | agent, gpui, qmacp, querymt, remote, providers, python, nix | none |
| test-support-crates (support) | `Cargo.toml` | 1 | yes | agent, gpui, qmacp, querymt, remote, providers, python, nix | none |
| test-support-crates (support) | `Cargo.lock` | 1 | yes | agent, gpui, qmacp, querymt, remote, providers, python, nix | none |
| test-support-crates (support) | `.github/actions/rust-setup/**` | 1 | yes | agent, gpui, qmacp, querymt, remote, providers, python, nix, native-abi | none |
| test-support-crates (support) | `.github/workflows/test-support-crates.yml` | 1 | yes | none | none |
| test-providers (providers) | `crates/providers/**` | 17 | yes | agent, remote | 12 of 17 files |
| test-providers (providers) | `crates/querymt/**` | 1 | yes | agent, gpui, querymt, remote, support, python, native-abi | none |
| test-providers (providers) | `crates/provider-common/**` | 1 | no | agent, support, python | 1 of 1 files |
| test-providers (providers) | `Cargo.toml` | 1 | yes | agent, gpui, qmacp, querymt, remote, support, python, nix | none |
| test-providers (providers) | `Cargo.lock` | 1 | yes | agent, gpui, qmacp, querymt, remote, support, python, nix | none |
| test-providers (providers) | `.github/workflows/test-providers.yml` | 1 | yes | none | none |
| test-python-packages (python) | `crates/py/**` | 2 | yes | none | none |
| test-python-packages (python) | `crates/agent*/**` | 20 | yes | agent, gpui | 1 of 20 files |
| test-python-packages (python) | `crates/querymt/**` | 1 | yes | agent, gpui, querymt, remote, support, providers, native-abi | none |
| test-python-packages (python) | `crates/querymt-remote/**` | 1 | yes | agent, remote | none |
| test-python-packages (python) | `crates/querymt-utils/**` | 1 | yes | agent, qmacp, remote, support | none |
| test-python-packages (python) | `Cargo.toml` | 1 | yes | agent, gpui, qmacp, querymt, remote, support, providers, nix | none |
| test-python-packages (python) | `Cargo.lock` | 1 | yes | agent, gpui, qmacp, querymt, remote, support, providers, nix | none |
| test-python-packages (python) | `.github/actions/rust-setup/**` | 1 | yes | agent, gpui, qmacp, querymt, remote, support, providers, nix, native-abi | none |
| test-python-packages (python) | `.github/workflows/test-python-packages.yml` | 1 | yes | none | none |
| nix (nix) | `flake.nix` | 1 | yes | none | none |
| nix (nix) | `flake.lock` | 1 | yes | none | none |
| nix (nix) | `nix/**` | 1 | yes | none | none |
| nix (nix) | `Cargo.toml` | 1 | yes | agent, gpui, qmacp, querymt, remote, support, providers, python | none |
| nix (nix) | `Cargo.lock` | 1 | yes | agent, gpui, qmacp, querymt, remote, support, providers, python | none |
| nix (nix) | `.github/workflows/nix.yml` | 1 | yes | none | none |
| test-native-abi (native-abi) | `crates/querymt/src/plugin/**` | 1 | yes | agent, gpui, querymt, remote, support, providers, python | none |
| test-native-abi (native-abi) | `crates/querymt/src/chat/**` | 1 | yes | agent, gpui, querymt, remote, support, providers, python | none |
| test-native-abi (native-abi) | `crates/querymt/src/completion/**` | 1 | yes | agent, gpui, querymt, remote, support, providers, python | none |
| test-native-abi (native-abi) | `crates/querymt/src/embedding/**` | 1 | yes | agent, gpui, querymt, remote, support, providers, python | none |
| test-native-abi (native-abi) | `crates/querymt/src/stt/**` | 1 | yes | agent, gpui, querymt, remote, support, providers, python | none |
| test-native-abi (native-abi) | `crates/querymt/src/tts/**` | 1 | yes | agent, gpui, querymt, remote, support, providers, python | none |
| test-native-abi (native-abi) | `crates/querymt/src/error.rs` | 1 | yes | agent, gpui, querymt, remote, support, providers, python | none |
| test-native-abi (native-abi) | `crates/querymt/Cargo.toml` | 1 | yes | agent, gpui, querymt, remote, support, providers, python | none |
| test-native-abi (native-abi) | `crates/native-plugin-fixture/**` | 1 | yes | none | none |
| test-native-abi (native-abi) | `.github/actions/rust-setup/**` | 1 | yes | agent, gpui, qmacp, querymt, remote, support, providers, python, nix | none |
| test-native-abi (native-abi) | `.github/workflows/test-native-abi.yml` | 1 | yes | none | none |

## Areas the old list selects and the new plan does not

- **`crates/provider-common/**` in `test-querymt.yml`, `test-querymt-remote.yml` and `test-providers.yml`** (the expected one). `querymt` (the `querymt` area), `querymt-remote` and the five tested providers (`qmt-anthropic`, `-codex`, `-kimi-code`, `-ollama`, `-openai`) do not depend on `querymt-provider-common`; only `querymt-agent-providers`, `querymt-agent`, `querymt-cli`, `querymt-recipes`, `qmt-llama-cpp` and `qmt-mrs` do, so a change there selects the agent area, `support` (cli) and `python` (through `querymt-agent`), and nothing else. For `test-support-crates.yml` the same path stays selected (`support`).
- **`crates/providers/**` in `test-providers.yml`**: the files of providers outside the five of the matrix (`alibaba`, `deepseek`, `google`, `groq`, `izwi`, `llama-cpp`, `mistral`, `moonshot`, `mrs`, `openrouter`, `xai`, `zai`) select no `providers` job. The old workflow started for them, but every matrix entry skipped its steps (`changed` false), so no test ran; nothing is lost. Providers that other packages depend on select those (`agent`, `remote` appear in the list above).
- **`crates/agent*/**` in `test-python-packages.yml`**: `crates/agent-session-core/**` no longer selects `python`: neither `querymt-py` nor `querymt-agent-py` depends on `querymt-agent-session-core` (the kernel has it as a dev-dependency only). Every other `crates/agent*` package selects `python` through `querymt-agent`.

Everything else the old lists select, the new plan selects. Every `Also selected` area is named in the table; the paths of `shared` (`Cargo.toml`, `Cargo.lock`, `.cargo/**`, `.config/**`, `rust-toolchain.toml`, `.github/actions/rust-setup/**`) select every area, as the old lists did for the workflows that carried them (and `native-abi` only for `.github/actions/rust-setup/**` and `crates/querymt/**`, because it opts out of `shared` and keeps its own list).
