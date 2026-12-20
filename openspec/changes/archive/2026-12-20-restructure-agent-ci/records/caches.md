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

## State after, task 6.3

`cache-cleanup.yml` was rewritten (triggers `pull_request` closed, a daily schedule and `workflow_dispatch`; one job; design D11) and started by hand on `chore/refactor_ci` three times. It deletes at most 600 caches per run, largest first, because the hourly limit of the job's token (1000 calls) covers the listing (about 100 calls) and about 700 deletions.

| Run | Commit | Caches before | Selected | Deleted | Failed | Note |
|---|---|---|---|---|---|---|
| 50593456360 | `331db12fa` | 8674 (10.8 GB) | 1807 | 976 | counted 97,227 error lines | The first version had no cap and 8 parallel deletions; it hit the API limit after about 976 and counted every refused call as a failure. Led to the cap and to the limit message ("the next run continues"). |
| 50600099479 | `095690396` | 6863 (10.8 GB) | 831 | 600 | 0 | |
| 50618749021 | `4b212858b` | 10,000 as listed (10.55 GB; the usage call says 10,833 and 11.03 GB; the paginated listing stops at 10,000) | 997 | 600 | 0 | 11:23 to 11:26 UTC; after it 10,000 as listed and 10.44 GB |

Run 50618749021, the cache list before and after by ref (`gh api --paginate 'repos/querymt/querymt/actions/caches?per_page=100'`, read just before the start and after the end):

| Ref | Before | After | Open pull request? |
|---|---|---|---|
| `refs/pull/1428/merge` | 8993 (7.24 GB) | 8993 | yes, #1428 |
| `refs/heads/chore/refactor_ci` | 1848 (0.85 GB) | 1248 | no (branch scope) |
| `refs/heads/dev` | 10 (2.94 GB) | 10 | |

The 600 ids that are in the list before and not after are all `refs/heads/chore/refactor_ci` (0.37 GB): no cache of an open pull request or of `dev` was deleted. The open pull requests listed by `gh pr list` are 30; of them only #1428 has caches in the store (the others were evicted by GitHub while #1428's runs wrote about 4 GB of sccache into its own scope: 1414, 1416, 1419, 1422 and 1321 held caches on 2026-12-20 06:00 and held none at 11:00).

**What is not as the task says:** the caches of the branch's scope are not all gone after one run: 1248 remain, and the cap takes 600 per run, so two more runs (or the daily schedule) remove them. The caches of closed pull requests: none were in the store, and none of the three runs found one to select beyond the branch scope. A pull request's own scope is deleted when it closes (`pull_request` closed); #1428 stays open, so its 7.24 GB stay, which is the reason the store is over the limit of 10 GB now.
