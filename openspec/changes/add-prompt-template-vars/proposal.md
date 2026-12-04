# Proposal

## Why

System prompt templates can only use the variables compiled into `querymt-agent-runtime` (`cwd`, `model`, `platform`, …; `KNOWN_TEMPLATE_VARS` in `crates/agent-runtime/src/template.rs`). Adding one means editing the allowlist, the context struct, the render call and the builder, then rebuilding and redeploying the agent. Profile authors need their own values (a team name, the current branch, a conventions file) in the system prompt without patching QueryMT.

The workarounds do not fit. `${ENV}` interpolation only reads the environment: it cannot read a file or run a command in the session's directory, it only matches upper-case names, and an unset variable without a default fails the whole config load. A `session_start` hook adds context to the first user turn, not to the system prompt.

## What Changes

- New `[agent.vars]` table: named values that system prompt templates read as `{{ vars.<name> }}`. Each value comes from one of four sources:
  - a literal string: `team = "platform"`
  - an environment variable read at session creation: `jira = { env = "JIRA_PROJECT", default = "PLAT" }`. An unset variable without `default` leaves the var undefined instead of failing the load.
  - a file read at session creation: `conventions = { file = "prompts/conventions.md" }`, relative to the config file's folder
  - a command run at session creation in the session's working directory, with a timeout: `branch = { command = "git branch --show-current", timeout_sec = 2 }`
- `[[delegates]]` entries accept `vars` too. A delegate gets the agent's vars plus its own, and its own win on a name clash.
- Values are resolved when a session is created, only for the names its templates reference, and are fixed for the life of the session like the built-in variables.
- A source that fails (unset env var without `default`, unreadable file, command that fails or times out) leaves the variable undefined and logs a warning. Session creation goes on, and a template can use `{{ vars.x | default("…") }}`.
- Config-load validation accepts `vars.<declared name>` and iteration over `vars`. It rejects undeclared `vars.*` names and `vars[...]` subscripts, so typos still fail at load. Declaring a name that is not a valid identifier is a load error.
- Values from files and commands are trimmed of trailing whitespace and capped in size. A file source must be a regular file and its read is bounded in size and time.
- A command that times out or prints more than the cap is killed. On Unix every process it started is killed with it; on Windows only the shell process is.
- `querymt/agents/add` refuses an agent that carries `vars`, and an agent added that way does not receive the configuration's vars. A client can therefore not make the agent read a file, an environment variable or a command's output on its behalf.
- Configuration and profile docs describe `[agent.vars]`, the sources, the failure behaviour and the trust model. JSON schema gains the new keys.
- **BREAKING** (config): `vars` is a new key in `[agent]` and `[[delegates]]`. Existing configs keep loading, but `vars` becomes a reserved name in templates. A template that uses a top-level `{{ vars }}` today already fails validation, so no working config changes behaviour.
- **BREAKING** (Rust API): `validate_template` takes the declared var names as a second argument. It is public as `querymt_agent_runtime::template::validate_template` and through the `querymt-agent` facade (`querymt_agent::template`).

## Non-goals

- Vars declared by repository content. `.agents` protocol profiles and project `.qmt/` folders cannot declare vars. Command and file sources run with the same trust as hooks: only from a config or profile the user chose.
- Vars on agents added at runtime through `querymt/agents/add`. They are refused, literal values included.
- Inheritance of `[agent.vars]` by delegates that are not in the loaded config (added through the Rust builders or at runtime). Only `[[delegates]]` entries inherit.
- Deprecated `[quorum]` / `[planner]` configs. They do not get `vars`.
- Refreshing values during a session. A value is read once at session creation.
- Caching values across sessions. Every new session, delegate sessions included, resolves again.
- Using vars in anything other than system prompt templates (slash commands, hook inputs, tool arguments).
- `{% include %}` and macros. They need more MiniJinja features and their own trust rules.
- GUI editing of vars in querymt-gpui.

## Capabilities

### New Capabilities
- `system-prompt-templates`: how system prompt templates are validated at config load and rendered per session, including user-declared variables (`[agent.vars]`), their sources, failure behaviour, delegate inheritance and which agents may declare or read them.

### Modified Capabilities
- None.

## Impact

- **Packages:**
  - `querymt-agent-runtime`:
    - config: `config/single.rs` `AgentSettings`, `config/delegates.rs` `DelegateConfig`, `config/schema.rs`, and the validation in `config/prompt.rs` and `config/loader.rs`
    - `template.rs`: validation, var resolution, context and rendering
    - `session/provider.rs`: resolving vars before the template context is built
    - `delegation/member.rs` (`MemberBuildSpec`, `MemberSpec::check_external`) and `delegation/roster.rs` (`RosterError`)
    - `agent/agent_config_builder.rs` and `hooks/runner.rs` (shared shell-spawn helper)
  - `querymt-agent`: `api/agent.rs` (root agent vars), the test call of `validate_template` in `profiles.rs`, and the facade re-exports; built and tested downstream.
  - `querymt-agent-py`: one new error code for the `agents/add` refusal in `crates/py/querymt-agent-py/src/lib.rs`. No other binding change.
  - `querymt-mobile-ffi`: no code change. iOS has no shell, so a `command` var always fails to start there and stays undefined.
- **Feature flags:** none. The code is feature-independent; the `remote` mesh-session path uses the same session creation.
- **Dependencies:** no new dependency. The MiniJinja feature `unstable_machinery` is enabled in `crates/agent-runtime/Cargo.toml` (crate-local) to read a template's token stream.
- **Public Rust API:**
  - new `VarSource` config type and `TemplateVars`
  - new `vars(...)` method on `SessionTemplateContextBuilder` and `AgentConfigBuilder::with_template_vars`
  - new variant on the `#[non_exhaustive]` `RosterError`
  - **BREAKING**: the `validate_template` signature
- **Config:** new `[agent.vars]` table and a `vars` key on `[[delegates]]` entries; JSON schema updated.
- **ACP:** `querymt/agents/add` answers a request whose agent has `vars` with an invalid-params error naming the agent. Before this change the same request failed as an unknown key, so no working client changes behaviour. No other ACP change.
- **Hooks, middleware, provider wire shapes, Extism contract, session DB schema, typeshare types:** unchanged. Rendered prompts are stored exactly as today.
- **Docs:** `docs/docs/agent/configuration.md`, `docs/docs/agent/profiles.md`, `docs/docs/agent/delegation.md` (the `agents/add` refusal), `crates/agent-runtime/knowledge/config.md`, plus a CHANGELOG entry under "Unreleased".
