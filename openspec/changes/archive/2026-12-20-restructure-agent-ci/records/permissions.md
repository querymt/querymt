# Permissions of the called workflows

A called workflow cannot hold more than its calling job grants (design D1). `ci.yml` sets `contents: read` at the top, and each calling job inherits it unless this table says more is needed. Read from the workflow files on this branch, 2026-12-20.

| Workflow | `permissions:` block | What its jobs use | Granted by `ci.yml` |
|---|---|---|---|
| `lint.yml` | `contents: read` | checkout; `cargo fmt`; `cargo hakari` | `contents: read` |
| `test-agent.yml` | `contents: read` | checkout; rust-setup (Actions cache, sccache: the runtime token, not `GITHUB_TOKEN`); Codecov upload with `secrets.CODECOV_TOKEN` | `contents: read` |
| `knowledge.yml` | `contents: read` | checkout; `actions/cache/restore` and `save` (runtime token); builds and runs the tool | `contents: read` |
| `extended.yml` | `contents: read` | checkout; rust-setup; `cargo install`; `rust-analyzer scip`; `pip install` | `contents: read` |
| `test-gpui.yml` | `contents: read` | checkout; rust-setup; apt; Codecov upload with `secrets.CODECOV_TOKEN`; headless Chrome | `contents: read` |
| `test-qmacp.yml` | `contents: read` | checkout; rust-setup; Codecov upload | `contents: read` |
| `test-support-crates.yml` | `contents: read` | checkout; rust-setup; Codecov upload | `contents: read` |
| `test-querymt.yml` | none | checkout (`contents: read`); rust-setup and `swatinem/rust-cache` (Actions cache, runtime token); Codecov upload with `secrets.CODECOV_TOKEN` | `contents: read` |
| `test-querymt-remote.yml` | none | checkout; rust-setup; `cargo hakari`; Codecov upload | `contents: read` |
| `test-providers.yml` | none | checkout; `dtolnay/rust-toolchain`; `swatinem/rust-cache`; Codecov upload | `contents: read` |
| `test-python-packages.yml` | none | checkout; `actions/setup-python`; rust-setup; `pip`, `maturin`, `pytest`; no `GITHUB_TOKEN` call | `contents: read` |
| `nix.yml` | none | checkout; `DeterminateSystems/nix-installer-action` and `magic-nix-cache-action` (Actions cache; no FlakeHub login, so no `id-token`) | `contents: read` |
| `test-native-abi.yml` | none | checkout; rust-setup; nextest | `contents: read` |

None of the twelve calls the API with `GITHUB_TOKEN` (`gh`, `GH_TOKEN`, `github.token`, `pull-requests`, `checks`, `statuses`, `id-token` and `packages` do not appear in them), so `contents: read` is enough everywhere. The one workflow that needs more is `cache-cleanup.yml` (`actions: write`, `pull-requests: read`), which `ci.yml` does not call.

The six without a block run today with the repository's default token permissions; under `ci.yml` they get `contents: read`. If `nix.yml` needs `id-token: write` after all, its first run through `ci.yml` (8.1) fails at the installer and the grant is added to that calling job.
