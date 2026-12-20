# Runs and measurements

Entries are added as the tasks produce them. Local measurements say so.

## 3.3 Codecov CLI

- Version `v11.3.2` (latest release of `codecov/codecov-cli` on 2026-12-20, `gh api repos/codecov/codecov-cli/releases/latest`).
- Download `https://cli.codecov.io/v11.3.2/linux/codecov` (18,466,776 bytes), SHA-256 `8e1bfb71661378530f6ea21e82b414095899e565cbb4cf555c613064be17b973`: computed locally with `shasum -a 256` and equal to the published `https://cli.codecov.io/v11.3.2/linux/codecov.SHA256SUM`.

## 4.3 Knowledge executable (local, macOS)

- Build command (the features are those of the `t-agent` alias, from `ci-changes.py agent-plan --packages '["querymt-agent"]'`): `cargo build --locked -p querymt-agent --example repository_knowledge --features dashboard-server,oauth,zbus-secret-service,systemd-credentials,remote`. Warm cache: 24.9 s.
- Debug executable 73,454,664 bytes; after `strip -S` (macOS; the workflow uses `strip --strip-debug` on Linux) 69,324,224 bytes. macOS keeps debug information in the object files, so this is not the Linux size; the Linux size is in the first run (8.1).
- `repository_knowledge --root . check` on the stripped executable: 18 `evidence_changed` warnings, exit 1 - the 18 of `records/baseline.md` (owner #1419; 8 in `crates/agent-services/knowledge/sessions.md`, 10 in `crates/agent/knowledge/profiles.md`). The edits of this change so far touch no file of the corpus, so there are no others.
- The acknowledge commands the job prints, from the same executable (first three of 18):

```
repository_knowledge acknowledge 'crates/agent-services/knowledge/sessions.md' --record 'section:["Session storage and history","Where a session lives"]' --apply
repository_knowledge acknowledge 'crates/agent-services/knowledge/sessions.md' --record 'section:["Session storage and history"]' --apply
repository_knowledge acknowledge 'crates/agent-services/knowledge/sessions.md' --record 'section:["Session storage and history","Providers"]' --apply
```

- `python3 scripts/ci-changes.py knowledge-key` on the tree at `5d0b8f4a5` (the base of the key, `HEAD`): `knowledge-bin-v1-local-local-72f19ff8e931f399`, the same on two calls.

## 5.1 to 5.3 Extended set (local, macOS)

- `cargo check --locked -p querymt-mobile-ffi`: passes (23 warnings of its own; not `-D warnings`).
- `cargo nextest run --locked --profile ci -p querymt-agent --lib --tests --features dashboard-server,oauth -E 'test(/mesh_section_in_a_build_without_the_mesh_feature/)'`: 1 passed, 679 skipped.
- `cargo build --locked -p qmt-openai --release --target wasm32-wasip1`: passes (20 s warm).
- `scripts/generate-types.sh` with `typeshare-cli 1.13.4` (`cargo install --locked --version 1.13.4 typeshare-cli`, 15 s): writes `target/generated/types.ts`, 104,378 bytes, 3,678 lines.
- Boundary: `rust-analyzer scip crates/{agent-kernel,agent-mesh,agent-scheduler,agent}` in parallel (about 4 min each; all four exit 0), then `scripts/arch-boundary.py --dir target/scip-ci --expect-zero 'kernel->mesh' --expect-zero 'kernel->root' --expect-zero 'kernel->scheduler' --expect-zero 'mesh->*' --expect-zero 'scheduler->*'` with `protobuf==7.36.2` (the version `scripts/scip_pb2.py` was generated with): exit 0, and "references without a D1 edge: 78", all `kernel -> testkit`, the one edge `records/stage-3.md` expects.

## 6.2 Network settings (local, macOS)

- `.cargo/config.toml` has `[net] retry = 10` and `git-fetch-with-cli = true`.
- `cargo fetch --locked` after removing the `kimi-auth` git dependency's database and checkout from `~/.cargo/git` (`db/kimi-auth-ad4c2ea5a80b65c7`, `checkouts/kimi-auth-ad4c2ea5a80b65c7`): "Updating git repository `https://github.com/querymt/kimi-auth`", exit 0, checkout `6efe8f2` restored (1 s). The first run, with only the database removed, also succeeded.
- `mike` is pinned to the head commit of `squidfunk/mike` on 2026-12-20, `c6935e99fd13a3a4e752393febf08f69940e337c` ("Bump version to 2.2.0+zensical-0.1.2", 2026-12-17): `docs/requirements.txt` has `mike @ https://github.com/squidfunk/mike/archive/c6935e99fd13a3a4e752393febf08f69940e337c.zip`.
- In a fresh virtual environment (Python 3.15; the docs workflows use 3.11, which is not installed here, and `zensical` has no distribution for Python 3.9) `pip install -r docs/requirements.txt` succeeds and `mike --version` prints `mike 2.2.0+zensical-0.1.2` (with `zensical 0.1.7`).

## 6.1 Timeouts

`scripts/ci-changes.py check` reports no missing timeout in any workflow; its only finding is `.github/workflows/ci.yml`, which task 7.2 creates. `actionlint` over `.github/workflows` is clean with `.github/actionlint.yaml`, which ignores per file the findings that were in the workflows before this change (the `freebsd` runner label of `build.yml`; shellcheck `SC2086`, `SC1090`, `SC2181`, `SC2076`, `SC2337` in five files; the `actions-rs/toolchain@v1` runner notice of `publish-providers.yml`): at `HEAD` the same five files report 5, 7, 2, 3 and 2 findings.
