# Deviations

## DEV-1: Retrieval-usable marker is a shared counter, not an `AtomicBool`
- Ref: design.md D5; tasks.md 5.2
- Planned: a runtime-scoped `Arc<AtomicBool>` set in `AgentConfigBuilder::build` when `should_attach` holds; `attach_policy` logs the warning only when it is unset. The existing test `excluded_retrieval_tools_are_reported_as_a_configuration_mismatch` is to pass unchanged.
- Implemented: a runtime-scoped `Arc<AtomicUsize>` counting the agents that can use both retrieval tools, plus a per-config flag `counted_in_retrieval_usable` (whether the agent counted itself when built). `attach_policy` logs the warning only when no agent other than itself is counted (`AgentConfig::another_agent_has_retrieval_tools`). Field names (`repository_retrieval_usable`, `with_repository_retrieval_marker`) follow the design.
- Why: the existing test builds an agent with usable tools and then adds the `repo_knowledge_get` deny to the built config (`config.tool_config.deny`). With a plain boolean set at build time the agent would mark itself usable and the test would stop reporting; a counter that excludes the agent's own build-time contribution keeps the test unchanged and gives the same result for rosters (a root and delegates that all exclude the tools are reported; an agent is not reported while another one can use the tools).
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted. The decision of D5 (the report asks the runtime, built-time marker shared by root and members, not stored in the registry, existing test unchanged) is kept; only the marker's type differs, and a boolean could not satisfy D5's own condition that `excluded_retrieval_tools_are_reported_as_a_configuration_mismatch` passes unchanged. Checked that no production path builds a counted config twice for one agent (the middleware factory config in `member.rs` `apply_middleware_from_config` has neither registry nor marker; the root is built once in `delegation/root.rs`), so the count is one per agent. design.md D5 updated to describe the counter.

## DEV-2: OAuth test pair fails in the sandbox without NO_PROXY
- Ref: tasks.md 7.2 (`cargo t-agent`)
- Planned: `cargo t-agent` passes unmodified.
- Implemented: ran `cargo t-agent` with `NO_PROXY=127.0.0.1,localhost` (610 passed). Without it `auth_mcp_profiles::profile_only_oauth_server_is_listed_and_startable` and `strict_scopes_refuse_a_wider_grant` fail in this sandbox on a request to `http://127.0.0.1:<port>/register` (`error sending request`); both pass with it. Not related to this change (OAuth dynamic client registration).
- Why: the environment routes loopback HTTP through a proxy.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted. Environmental, outside this change (no OAuth code changed). In the review run `cargo t-agent` passed unmodified without `NO_PROXY` (610 passed, 2 skipped); tasks.md 7.2 records the counts.
