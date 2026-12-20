# Oracle records (design D4)

Taken on 2026-12-18 in a detached worktree (`/Users/wiking/qmt/querymt-dev-oracle`) at the `dev` tip
**`4767bd2efb20407d4ae7f579ce99d949b5a334cb`** (`chore(llama-cpp): update llama.cpp to b13435 (#1398)`).

| File | How | Lines |
|---|---|---|
| `dev-nextest-names.txt` | `tools/nextest-names.sh` run in that checkout. It read the 8 `t-*` aliases of `dev` (`t-agent`, `t-runtime`, `t-services`, `t-sqlite`, `t-knowledge`, `t-index`, `t-protocol`, `t-core`; `t-gpui` skipped). Exit 0. | 6794 |
| `dev-types.ts` | `scripts/generate-types.sh` (typeshare 1.13.4), the file `target/generated/types.ts`. Exit 0. | 3678 |
| `dev-capabilities.diff` | `git diff cdf36c9d1 4767bd2ef -- crates/agent-runtime/src/control/capabilities.rs` | 33 |
| `allowed-missing.txt` | The 11 missing names that task 10.5 of the split change allows (`split-runtime-into-kernel-and-extensions/checks-10.4-10.5/logs/countcheck-result.txt`, 19-alias set): the 10 known names of 4.4/4.5 and 7.11, and the 10.3 Q8 rename `delegate_assignment_ext_requests_register_session_ownership` (now `session_ext_requests_register_session_ownership`). | 11 |

`dev-capabilities.diff` adds the field `steering_discard` (doc comment, `#[serde(default)]`), sets it to `true` in `get_capabilities`, and asserts `wire["features"]["steering_discard"]` in the test that asserts `session_mcp_replace`. It adds no method name and no notification name, so design D7 needs no extension.

The typeshare file holds no absolute path, so it can be compared byte for byte with the output of another checkout.
