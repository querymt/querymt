# Timeouts (task 1.2, design D6)

Rule: three times the longest of the job's last ten successful runs, rounded up to a multiple of 5, at least 10. Jobs with no successful run get 30 (existing job). GitHub caps a hosted job at 360 minutes, so values above that are written as 360.

Longest duration is over the matrix entries of the job, from the last ten successful runs of the workflow (`gh api repos/querymt/querymt/actions/workflows/<file>/runs?status=success`, then each run's jobs). Jobs that call a reusable workflow (`uses:`) are not listed.

| Workflow | Job | Longest (min) | Run | Existing timeout | Timeout |
|---|---|---|---|---|---|
| build.yml | build | none | - | - | 30 (no successful run) |
| build.yml | desktop | none | - | - | 30 (no successful run) |
| build.yml | desktop-package | none | - | - | 30 (no successful run) |
| build.yml | desktop-web | none | - | - | 30 (no successful run) |
| cache-cleanup.yml | cleanup | none | - | - | 30 (no successful run) |
| docs-preview.yml | deploy_preview | 0.6 | 50532772459 | - | 10 |
| docs-preview.yml | cleanup_preview | 0.3 | 50454987216 | - | 10 |
| lint.yml | format | 0.4 | 50571190965 | - | 10 |
| lint.yml | hakari | 3.1 | 50578711692 | - | 10 |
| native-create-manifests.yml | create-multi-platform-manifests | none | - | - | 30 (no successful run) |
| nightly.yml | check-changes | 0.7 | 49664536201 | - | 10 |
| nightly.yml | release | 5.3 | 49360125606 | - | 20 |
| nix.yml | format | 0.4 | 50532772358 | - | 10 |
| nix.yml | nix-build | 4.3 | 50532772358 | - | 15 |
| publish-docs.yml | deploy | 0.5 | 50454996967 | - | 10 |
| publish-izwi.yml | changes | 0.3 | 49092114169 | - | 10 |
| publish-izwi.yml | build | 16.6 | 49581323617 | - | 50 |
| publish-llama-cpp.yml | changes | 0.3 | 50093279313 | - | 10 |
| publish-llama-cpp.yml | build | 227.4 | 49767068315 | - | 360 (capped) |
| publish-mrs.yml | changes | 0.2 | 50421969433 | - | 10 |
| publish-mrs.yml | build | 26.3 | 50172556060 | - | 80 |
| publish-providers.yml | detect-changes | 0.2 | 50461798235 | - | 10 |
| publish-providers.yml | publish-providers-json | none | - | - | 30 (no successful run) |
| publish-providers.yml | publish-plugins | 0.1 | 50305143230 | - | 10 |
| publish-querymt-agent-pypi.yml | validate-version | 0.2 | 50172555930 | - | 10 |
| publish-querymt-agent-pypi.yml | wait-for-querymt-release | 0.1 | 48807685158 | - | 10 |
| publish-querymt-agent-pypi.yml | build-querymt-agent | 53.0 | 50172555930 | - | 160 |
| publish-querymt-agent-pypi.yml | build-querymt-agent-sdist | 2.9 | 48807685158 | - | 10 |
| publish-querymt-agent-pypi.yml | publish-querymt-agent | 0.6 | 50172555930 | - | 10 |
| publish-querymt-pypi.yml | validate-version | 0.2 | 48807685216 | - | 10 |
| publish-querymt-pypi.yml | build-querymt | 27.2 | 50172555939 | - | 85 |
| publish-querymt-pypi.yml | build-querymt-sdist | 3.6 | 50172555939 | - | 15 |
| publish-querymt-pypi.yml | publish-querymt | 0.8 | 28182324861 | - | 10 |
| release.yml | gate | 0.4 | 48807685240 | - | 10 |
| release.yml | release | 0.9 | 48807685240 | - | 10 |
| renovate-hakari.yml | hakari | 3.6 | 50306098558 | - | 15 |
| test-agent.yml | detect | 0.7 | 50579485514 | - | 10 |
| test-agent.yml | clippy | 10.1 | 50568459394 | 45 | 35 |
| test-agent.yml | standalone | 16.1 | 50571191006 | - | 50 |
| test-agent.yml | test | 17.3 | 50571191006 | 60 | 55 |
| test-gpui.yml | clippy | 7.7 | 50459356233 | - | 25 |
| test-gpui.yml | test | 10.9 | 50561196521 | - | 35 |
| test-gpui.yml | web | 10.4 | 50568459341 | - | 35 |
| test-gpui.yml | dashboard-embed | 21.5 | 50461798259 | - | 65 |
| test-native-abi-extended.yml | fixture-extended | 33.4 | 49925986094 | - | 105 |
| test-native-abi-extended.yml | miri | 4.1 | 50172527414 | - | 15 |
| test-native-abi.yml | fixture | 7.5 | 50273107351 | - | 25 |
| test-providers-native.yml | detect-changes | 0.2 | 50575784182 | - | 10 |
| test-providers-native.yml | test-izwi | none | - | - | 30 (no successful run) |
| test-providers-native.yml | test-llama-cpp | none | - | - | 30 (no successful run) |
| test-providers-native.yml | test-mrs | none | - | - | 30 (no successful run) |
| test-providers.yml | detect-changes | 0.1 | 50571191060 | - | 10 |
| test-providers.yml | test | 4.1 | 50575784192 | - | 15 |
| test-python-packages.yml | test-python-packages | 16.1 | 50565024899 | - | 50 |
| test-qmacp.yml | clippy | 6.6 | 50571190973 | - | 20 |
| test-qmacp.yml | test | 7.7 | 50568459350 | - | 25 |
| test-querymt-remote.yml | test | 7.5 | 50512915542 | - | 25 |
| test-querymt-remote.yml | standalone | 6.3 | 50489752128 | - | 20 |
| test-querymt.yml | clippy | 5.6 | 50489752141 | - | 20 |
| test-querymt.yml | test | 7.2 | 50489752141 | - | 25 |
| test-support-crates.yml | clippy | 6.1 | 50565024911 | - | 20 |
| test-support-crates.yml | test | 8.8 | 50568459327 | - | 30 |

Rows: 62. Job blocks without `uses:` across `.github/workflows/*.yml`: 62.

Job blocks counted with `awk` over the `jobs:` section of every workflow file: 67; of those 5 have `uses:` (reusable-workflow callers, no timeout possible), leaving 62 rows.
