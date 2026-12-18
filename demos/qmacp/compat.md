# qmacp compatibility probe

Run on 2026-12-12. See `probe.sh` and `target/qmacp-demos/probe/` for the checks and raw evidence.

| Check | qmt (1.0.0) | claude (0.114.0) | codex (2.13.0) | opencode (2.5.0) |
| --- | --- | --- | --- | --- |
| 1 | pass | pass | pass | pass |
| 2 | pass | pass | pass | pass |
| 3 | pass | pass | pass | pass |
| 4 | pass | pass | pass | pass |
| 5 | pass | pass | pass | pass |
| 6 | fail isolation | pass | pass | n/a |
| 7 | pass | pass | pass | pass |
| 8 | pass | pass | pass | pass |
| 9 | fail unsupported -32601 | pass | pass | fail unsupported -32601 |
| 10 | pass | pass | pass | pass |

The QueryMT column is from the isolated retest in
`target/qmacp-demos/qmt-local/probe/` using `codex/gpt-5.6-luna` and the Codex
WASM provider built from this checkout. At the time, the cached Codex 0.6.0
plugin failed to initialize (`missing field api_key`). After the operator
refreshed the cache to Codex 1.0.0, the private demo recheck with neither
`QMTCODE_BIN` nor a provider override reached ACP but its prompt failed with
`-32010` (`No credentials found for provider 'codex'`). The default `qmtcode`
example build does not enable OAuth or the keyring backends, so that recheck
could not verify inference with the refreshed plugin. The live demo kept the
known working OAuth-enabled binary and local plugin wrapper for that run.
With the OAuth/keyring-enabled build from `setup.sh`, the standard registry
and included profile passed QueryMT checks 1 and 2 without a binary or
provider override. The pinned Claude and Codex adapters worked after login;
OpenCode 2.5.0 worked without a login.

- QueryMT reached idle; other agents returned from the prompt RPC. All four
  reported usage for check 2.
- Both QueryMT forks wrote in the original worktree despite the distinct cwd
  on the wire. Claude and Codex wrote next to the correct marker in each
  worktree. OpenCode announced no forkable cursor.
- Under `reject-once`, QueryMT (`build`) and Claude (`default`) requested
  approval for edit and shell and did not write. Codex (`agent`) and OpenCode
  (`build`) did both operations without requesting approval. Check 8 measures
  behavior; a pass does not imply that the agent asks for permission.

Only agents passing check 2 should be selected for demos that use a model.
