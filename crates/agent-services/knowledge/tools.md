---
id: pilot-tools
title: Tool system
description: How tools are declared, how model arguments are normalized and validated, and how file access drives scheduling.
tags: tools, arguments, validation, scheduling, permissions
knowledge_paths: ["crates/agent-services/src/tools/**"]
knowledge_sources: ["crates/agent-services/src/tools/args.rs", "crates/agent-services/src/tools/tool.rs", "crates/agent-services/src/tools/context.rs", "crates/agent-services/src/tools/registry.rs"]
---

# Tool system

## The Tool trait

A built-in tool implements `Tool` (`crates/agent-services/src/tools/tool.rs`, in a file of its own
so edits to `context.rs`, which holds the types it uses, do not move the trait): a `name`, a
schema (`definition`), whether it leaves workspace files untouched (`is_read_only`, which skips
the workspace snapshot), the approval it demands regardless of the agent's `permissions`
(`default_approval`), the capabilities it needs (`required_capabilities`), an execution class,
optional argument aliases (`arg_aliases`, `wrap_single_item`), a declared `file_access`, and
`call`, which returns bounded `ToolResultPart`s. `truncation_hint`, `truncate_result`,
`after_call`, `restricted_definition`, `initialize` and `cleanup` are optional. `after_call`
runs after a call succeeded and its batch is ordered, before the result is stored: through
`AfterCallCx` it may rewrite the stored result and arguments and it may return a `WaitTicket`
that makes the turn wait for something the call started (`write_file` records an artifact
there; `delegate` starts the delegation). `restricted_definition` is the definition offered on
a restricted turn (`RestrictedCx`); the default `None` means the tool is not offered there
(`read_tool` drops its `root` argument, `shell` offers its normal definition, and `delegate`
offers only local, non-isolated members and no workspace).
`CapabilityRequirement` is defined in `querymt_agent_core::delegation::capability` and is
re-exported from `context.rs`. `truncate_result` lets a tool cut its own over-long
result (the runtime otherwise keeps the first lines and bytes of the text); `shell` uses it to
keep `exit_code` and the end of stdout and stderr and to save the full output as plain text.
The shell tool also emits a transient `ToolCallProgress` every 10 seconds while a command runs
and kills a command after `timeout_secs` (default 1800). `ToolRegistry` (`crates/agent-services/src/tools/registry.rs`) finds tools by name
(`find`) and lists their definitions. Built-in
tools live in `crates/agent-services/src/tools/builtins/`, one file per tool; `AgentToolContext`
(`crates/agent-services/src/tools/context_impl.rs`) is the agent's implementation of `ToolContext`
(`tool_context.rs`), the session-scoped handle every tool receives.

Execution classes (`ToolExecutionClass`, `context.rs`): `ParallelSafe` (default),
`SerialStateful`, `ClarificationBoundary`.
Anything not `ParallelSafe` runs alone.

## Effective arguments

`normalize_arguments` (`crates/agent-services/src/tools/args.rs`) turns what the model emitted into *effective*
arguments before validation, scheduling and execution. The raw model output is kept for
history and provider replay. Two kinds of repair exist: built-in-only, tool-declared
(alias renames, wrapping flat fields into a one-element array) and generic, schema-driven
(a JSON string where an array or object is declared, an integer string where an integer is
declared). Union schemas and string-typed values are never repaired, broken JSON is never
"fixed", and normalizing twice changes nothing.

## Validation

`crates/agent-services/src/tools/validation.rs` validates effective arguments against the tool's JSON schema
and reports every violation, one line each, with a bounded echo of the offending value and
a "did you mean" hint for near-miss key names. Malformed outer JSON is rejected earlier
as invalid input.

## File access and scheduling

Each call declares a `FileAccess` (`context.rs`): `None` (the default, and what a call with
unparseable arguments must return), `Paths` (the scopes it reads as `ReadScope`s, the files it
writes, and `tree_writes`: directories it removes or replaces as a whole, to which read
filters do not apply), `Unknown` (may touch any file, e.g. a shell command) or `Any` (treated
as reading and writing every file, used when access could not be determined at all). `crates/agent-services/src/tools/path.rs` gives every spelling of a path one identity
(relative, absolute, through a symlink), so the scheduler and the parallel-edit guard
agree on when two calls touch the same file. `crates/agent-services/src/tools/read_scope.rs` records the filter
a directory walker (`search_text`, `glob`, `ls`) applies, so such a read waits only for
writes it could actually observe. Scheduling itself is in
[execution.md](../../agent-kernel/knowledge/execution.md).

## Tools worth knowing

`index` returns a structural outline of one file and refuses directories;
`get_symbol` and `get_function` return a symbol body; `repo_knowledge_*` read repository
documentation (see [repository-knowledge.md](../../agent-knowledge/knowledge/repository-knowledge.md)); the legacy
`knowledge_*` tools work on session memory and are unrelated. `question` asks all its
questions as one form through `ToolContext::ask_questions` (one required property per question,
`q0`, `q1`, …, source `builtin:question`), so the user answers and can revise every question
before any answer reaches the agent; the result lists the answers per question in order. Only a
context with an elicitation channel can ask; without one the call fails.
