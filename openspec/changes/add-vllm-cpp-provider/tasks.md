# Tasks

Use the project dev shell. For model-free provider tests run `cargo nextest run --locked -p qmt-vllm-cpp --no-default-features --features native --lib --tests`. Use named features, never `--all-features`. Test scenarios through production paths; use channel barriers for ordering. Live checks require the opt-in below; a skipped test is not evidence.

## Compatibility

- [x] Preserve `revision` and draft `hf_revision` through host pruning; default packages exclude the native engine.
- [x] Validate the locked native workflow with `actionlint` and the CI change detector.
- [x] Verify prefill metadata through the plugin, including canonical accumulation, cancellation, reuse and overflow.
- [x] Exercise model-free and opt-in CPU suites separately, including loading the built plugin.

## 1. Native package

- [x] 1.1 Check prerequisites for building the bundled engine and running the public checkpoint.
- [x] 1.2 Add the provider manifest, lockfile and hakari exclusion without changing shared host code.
- [x] 1.3 Build the CPU library; the cold build fit the existing native CI lane.
- [x] 1.4 Load `vllm_cpp` and `llama_cpp` together through the native host without registration conflicts.

## 2. Configuration

- [x] 2.1 Validate the schema, types, ranges and unknown direct keys in `VllmCppConfig`.
- [x] 2.2 Pass host-built system prompts and pruned keys through real schema pruning.
- [x] 2.3 Refuse explicit CUDA on a non-CUDA build before model resolution.
- [x] 2.4 Verify factory description, custom models and configured model listing.
- [x] 2.5 Check configuration tests, formatting and lint.

## 3. Resolution and sharing

- [x] 3.1 Resolve local paths first; verify Hub forms, pinned revisions, offline misses and conflicting keys.
- [x] 3.2 Check native load parameters, block arithmetic, overflow and mutually exclusive pool overrides.
- [x] 3.3 Test canonical local identity and repository identity independent of sampling settings.
- [x] 3.4 Count loads and resolutions across cache hits, concurrent opens and replacement with live owners.
- [x] 3.5 Check load diagnostics and warning for a positive operator cap.
- [x] 3.6 Check model, pool and engine tests, formatting and lint.

## 4. Requests

- [x] 4.1 Verify system, conversation and tool order, automatic choice and unsupported inputs.
- [x] 4.2 Check unchanged output limits, ignored reasoning effort and template arguments.
- [x] 4.3 Check request tests, formatting and lint.

## 5. Stream decoding

- [x] 5.1 Script native framing, including separate finish, usage and empty terminal events.
- [x] 5.2 Verify complete and cut calls, absent usage, finish mapping and malformed streams.
- [x] 5.3 Check decoder tests, formatting and lint.

## 6. Generation lifetime

- [x] 6.1 Drive production generation with scripted events, paused receivers, cancellation and panics.
- [x] 6.2 Check FIFO slots, cancellation before and after admission and failed thread creation.
- [x] 6.3 Verify bounded factory release, teardown order and providers surviving release.
- [x] 6.4 Check concurrency tests, formatting and lint.

## 7. Host integration

- [x] 7.1 Classify both context diagnostics, invalid requests, permanent errors and malformed output.
- [x] 7.2 Verify capabilities and equivalent streaming and blocking results.
- [x] 7.3 Inspect the built library through the host loader; the expected ABI and schema were exposed.
- [x] 7.4 Check the complete provider suite, formatting and lint.

## 8. Real model

- [x] 8.1 Check Qwen3 CPU framing, refusal, cancellation and shutdown; native can label a cut call `tool_calls`.
- [x] 8.2 Exercise the live CPU cases for reuse, concurrency, tools and continued use after errors.
- [x] 8.3 Verify a system prompt, file read and cancellation through an isolated agent.
- [x] 8.4 Exercise strict CUDA on a discrete GPU without CPU fallback.

## 9. Packaging

- [x] 9.1 Add a path-filtered, model-free native CI job with locked dependencies.
- [x] 9.2 Document the plugin, registration and limits in the provider guide, example and changelog.
- [x] 9.3 Check packaging and the documented configuration.

## 10. Integration checks

- [x] 10.1 Check reverse dependencies, hakari and shared-host scope.
- [x] 10.2 Verify the default workspace build excludes `vllm-cpp-sys`.
- [x] 10.3 Match provider scenarios to model-free or explicit live checks.
- [x] 10.4 Validate the OpenSpec change in strict mode.
- [x] 10.5 Report verified behavior separately from outstanding device checks.

## 11. Embedded bindings

- [x] 11.1 Verify scoped settings in bundled static and shared builds without mutating the process environment.
- [x] 11.2 Pin both bindings together; native supplies parser detection, GGUF metadata, resident weights and device prediction.

## 12. Configuration defaults

- [ ] 12.1 Verify concurrent first thread selection, both pools, prefill and cap overrides. Subprocess checks cover two factories, cache hits, invalid counts and conflicts; a latched native default may be unreported.
- [x] 12.2 Check both chat forms for all six sampling options, thinking shorthand, conflicts, schema pruning and engine reuse.

## 13. Parser and context

- [x] 13.1 Check native detection on both model forms, template variants, ambiguous markers, no match and explicit parser precedence.
- [x] 13.2 Reject `n_ctx` after host pruning; check explicit bypass and absent metadata.
- [x] 13.3 Assert idle eviction before preflight, failed replacement, live owners and reuse.
- [ ] 13.4 Verify real accelerator fit and fallback. Both formats passed CPU checks, synthetic memory boundaries, fixed pools and the unknown-device warning. Hub tests distinguish transport fallback from HTTP errors.

## 14. Local recipes

- [ ] 14.1 Check factory-specific references and option lists for bases and variants, including `num_blocks`; retain llama.cpp behavior and exact errors.
- [ ] 14.2 Test single and indexed weights, companion files, invalid or missing shards, revision isolation, atomic ref publication, progress, cancellation and disk checks.
- [ ] 14.3 Check CLI list/show (text and JSON), pull and run with a named alias, overrides and no warm-cache Hub access.
- [ ] 14.4 Check agent readiness, selection and SQLite restart with inherited Hub options cleared for both model forms; refuse peer requests and preserve llama.cpp offers.

## 15. User documentation

- [ ] 15.1 Check the model-only example, option comparison, limits, both recipes and changelog. Provider example parsing passed; verify recipe examples against the joined build.

## 16. Live and final checks

- [ ] 16.1 Repeat the opt-in suite through the agent. CPU verified one automatic tool call, a cut call, prefill cancellation and reuse, and admission above 4096 with a capped negative control.
- [ ] 16.2 Pull both recipe forms, disconnect the Hub and run CLI and agent after restart. A tool-bearing CPU prompt fit 8K; the 32K prefill run timed out and does not prove that budget.
- [ ] 16.3 Vulkan: run 16.1 and a recipe to answer using `native,vulkan` and `auto`. For each GPU record actual dispatch evidence, model, window, memory, fallbacks and skips (D27).
- [ ] 16.4 Metal: repeat on Apple silicon with `native,metal` and `auto`.
- [ ] 16.5 ROCm: repeat with `native,rocm`, matching HIP architecture and `auto`.
- [ ] 16.6 CUDA: repeat on the 8 GB Orin Nano with `native,cuda` and strict `cuda`; distinguish automatic fit from an explicit smaller size.
- [ ] 16.7 Run affected suites, agent compilation, reverse dependency checks, formatting, Clippy, hakari, repository knowledge checks and `openspec validate add-vllm-cpp-provider --strict`. Report gaps; no publication or merge.

For live provider checks use `QMT_RUN_LIVE_VLLM_CPP=1 cargo nextest run --locked -p qmt-vllm-cpp --no-default-features --features native --run-ignored only -E 'test(/live_tests::/)' --test-threads 1`, adding one accelerator feature per target. Use no runtime overrides or explicit parser in normal runs. Require output beyond 4096 tokens or direct proof of no native clamp, not an early stop.

## 17. Final provider follow-ups

- [x] 17.1 Forward opt-in `cuda-cutlass` and warn on CUDA without it. Check the feature graph and the model-free warning; CUDA runtime performance is a separate hardware check.
- [x] 17.2 Refuse the incompatible dense Qwen3 GGUF output head before weight load. Test explicit and automatic context sizing with metadata fixtures, including an allowed tied head.
