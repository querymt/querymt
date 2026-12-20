# Caches

State before this change, read on 2026-12-20 (about 06:00 UTC) on `dev` at the time of the read. Each number is next to the command that gave it.

## Limit and usage

| Command | Result |
|---|---|
| `gh api repos/querymt/querymt/actions/cache/storage-limit` | `max_cache_size_gb: 10` |
| `gh api repos/querymt/querymt/actions/cache/usage` | `active_caches_size_in_bytes: 10755053418` (10.76 GB), `active_caches_count: 7281` |

The usage is over the limit. The listing below was read a few seconds later and holds 8492 entries; the count moves while pull requests run, so the table is a snapshot, not a reconciliation with the usage call.

## Entries per ref and kind

Command: `gh api --paginate 'repos/querymt/querymt/actions/caches?per_page=100' --jq '.actions_caches[] | [.ref,.key,.size_in_bytes,.last_accessed_at]|@tsv'`, then grouped by ref and by key prefix (`sccache/` is sccache, `v0-rust-` is rust-cache, the rest is other).

| Ref | Kind | Entries | Size |
|---|---|---|---|
| `refs/heads/dev` | rust-cache | 2 | 5.44 GB |
| `refs/heads/dev` | sccache | 9 | 2.6 MB |
| pull requests | sccache | 8308 | 5.38 GB |
| pull requests | other (setup-python pip, nix installer, magic-nix-cache) | 173 | 0.50 GB |

The two rust-cache entries, both on `dev`:

| Key | Size |
|---|---|
| `v0-rust-gpui-dashboard-embed-Linux-x64-583c726f-9f37d03f` | 2.93 GB |
| `v0-rust-agent-test-Linux-x64-583c726f-9f37d03f` | 2.51 GB |

The hash part (`583c726f-9f37d03f`) is rust-cache's hash of `.cargo/config.toml`, `rust-toolchain.toml`, `Cargo.lock` and the members' `Cargo.toml`.

Pull requests (command: same listing, grouped by `refs/pull/<n>/merge`):

| Pull request | Entries | Size |
|---|---|---|
| 1416 | 3456 | 1.92 GB |
| 1419 | 1657 | 1.37 GB |
| 1427 | 1792 | 1.28 GB |
| 1414 | 1467 | 1.10 GB |
| 1422 | 108 | 0.16 GB |
| 1321 | 1 | 0.05 GB |

## rust-cache keys with and without an entry

Command: `rg -n 'shared-key|cache-key' .github`. The workflows name 15 distinct keys:

- With an entry (2): `gpui-dashboard-embed`, `agent-test`.
- Without an entry (13): `agent-clippy`, `agent-standalone`, `gpui-clippy`, `gpui-test`, `gpui-web`, `providers-test`, `querymt-native-abi`, `querymt-native-abi-extended`, `querymt-remote-test`, `querymt-remote-standalone`, `querymt-test`, `python-packages`, `small-crates`.

The design (Context) says "the other twelve"; the count is 13 on this read because `small-crates` is counted here as a key of its own. Nothing else differs.

## cache-cleanup.yml

| Command | Result |
|---|---|
| `gh run list -R querymt/querymt --workflow cache-cleanup.yml --limit 100 --json conclusion` grouped by conclusion | 61 runs, all `startup_failure`; first 2026-12-04T14:57:51Z, last 2026-12-19T07:49:23Z |
| `gh run view -R querymt/querymt 50461798430` | event `pull_request_target`, "This run likely failed because of a workflow file issue."; the run has no jobs (`actions/runs/50461798430/jobs` returns 0) |

The reason GitHub shows on the run page for the pull-request-target runs is "GitHub restricts `pull_request_target` on public repositories by default. To allow the event trigger, configure an Actions policy" (quoted from the run page in design.md, Context; the API and the CLI return no annotation text for a `startup_failure` run, so it is not reproduced here from a command).
The workflow file's only trigger is `pull_request_target` with `types: [closed]`, so it has never started a job: the caches of closed pull requests leave only by eviction.
