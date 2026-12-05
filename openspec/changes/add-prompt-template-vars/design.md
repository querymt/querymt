# Design

## Context

Today's template flow has two steps (`crates/agent-runtime/src/template.rs`, module docs):

1. **Config load.** `validate_template` checks every system prompt string against `KNOWN_TEMPLATE_VARS`, `KNOWN_TEMPLATE_FUNCTIONS` and the engine's built-in globals. It is called from `config/prompt.rs` `resolve_system_parts` (file and inline parts) and `config/loader.rs` `ensure_inline_system_parts` (inline TOML configs).
2. **Session creation.** `session/provider.rs` `SessionProvider::configure_new_session` fills a `SessionTemplateContextBuilder` (cwd, provider, model, `agent_id`, mesh). It then runs `builder.build().resolve_params(...)` inside `spawn_blocking_in_span`, and stores the rendered `LLMParams` in the session's LLM config row.

Constraints that shape this design:

- **Only config-loaded prompts are validated.** These prompts reach session creation without `validate_template`:
  - `.agents` profile bodies (`delegation/member.rs` `MemberBuildSpec::from_protocol_plan`)
  - delegates added at runtime (`agent/handle/roster_changes.rs` `apply_roster_add`)
  - prompts set through the Rust builders

  The one call in `crates/agent/src/profiles.rs` is a test (`code_meta_prompt_validates_and_renders_shell_tools`).
- **`validate_template` is public API.** `template` is a `pub mod` of `querymt-agent-runtime` and is re-exported by the `querymt-agent` facade (`crates/agent/src/lib.rs`).
- **Building and rendering run on a blocking thread.** `SessionTemplateContextBuilder::build` spawns `git` and `sw_vers`, and `render` may run the `available_commands` shell probe. Async work (reading files, running var commands) must finish before that closure starts.
- **MiniJinja's reference scan sees dotted paths only.** `Template::undeclared_variables(true)` returns `vars.team` for `{{ vars.team }}`, but only the base name `vars` for a subscript such as `{{ vars["team"] }}` (MiniJinja 3.1 `compiler/meta.rs`, `GetItem`).
- **Undefined values print as empty text, but an attribute lookup on an undefined value is a render error.** That is MiniJinja's default undefined behaviour, which `SessionTemplateContext::render` uses.
- **`${UPPER_CASE}` is filled at load.** `config/loader.rs` `interpolate_toml_value` replaces `${VAR}` / `${VAR:-default}` in every TOML string when the config loads. That also applies to the new `command` strings and literal values. System prompt files are interpolated too (`resolve_system_parts`); var files are not.
- **Two command runners exist.**
  - `hooks/runner.rs` `run_command_hook` runs `sh -c` (`cmd /C` on Windows) with a timeout. It decodes output lossily and does not kill the child on timeout.
  - `template.rs` `run_probe` runs the command probe in its own process group, kills the group before reaping the shell (`kill_process_group`) and caps the output it reads. It is synchronous and discards stdout on Windows.
- **Input from outside the process is checked before it is lowered.** `delegation/member.rs` `MemberSpec::check_external` refuses a client-supplied delegate whose system prompt names a file, so that a client cannot make the runtime read files on its behalf. Both `querymt/agents/add` and `LocalAgentHandle::add_roster_member` go through it (`apply_roster_add`). `add_roster_spec` takes an already lowered `MemberBuildSpec` from in-process callers and is not checked.
- **Per-agent values reach the provider through the builder.** `agent/agent_config_builder.rs` `AgentConfigBuilder::with_agent_id` sets `SessionProvider.agent_id` while the provider `Arc` is still unshared. The root agent calls it from `crates/agent/src/api/agent.rs`, and delegates from `delegation/member.rs` `build_local_member` using a `MemberBuildSpec` built by `MemberBuildSpec::from_delegate_config`.
- **Hooks know their config file's folder.** `HooksConfig.base_dir` is set by the loader (`build_config_from_toml_value`, only for file-based configs) and is passed to hook commands as `QMT_PROFILE_DIR` (`hooks/engine.rs` `spec_from_command`).

## Goals / Non-Goals

**Goals:**
- Resolve only the vars a session's prompts actually reference, before rendering, concurrently, with bounded time.
- Keep the template engine synchronous and the rendered-prompt storage unchanged.
- Validate declared names at load, using the same machinery as the built-in names.
- Keep one place that checks a var declaration, whichever way the config was built.

**Non-Goals:**
- A shared "command source" abstraction for hooks, MCP and vars. Vars reuse the hook runner's shell choice and the probe's process-group kill, but keep their own failure rules.
- Caching values across sessions.
- Validating prompts that are not validated today (`.agents` bodies, runtime-added delegates, builder prompts).

## Decisions

### 1. Config shape: a `VarSource` enum read entry by entry

`AgentSettings` (`config/single.rs`) and `DelegateConfig` (`config/delegates.rs`) gain `vars: BTreeMap<String, VarSource>`. `VarSource` has one variant per source:
- `Literal(String)`
- `Env { env, default: Option<String> }`
- `File { file: PathBuf }`
- `Command { command, timeout_sec: Option<u64> }`

The field uses `#[serde(default, deserialize_with = "deserialize_vars")]`, the pattern `system` already uses with `deserialize_system_parts`, and a `schemars(schema_with = ...)` function in `config/schema.rs` next to `schema_for_system_parts`. `DelegateConfig`'s hand-written `Debug` gains the field.

`deserialize_vars` reads the table as `BTreeMap<String, serde_json::Value>` (`serde_json` is already a dependency; it reads TOML and JSON alike) and converts each entry with its name in hand:
- a string becomes `Literal`
- a table must have exactly one of `env`, `file`, `command`; `default` is allowed only with `env` and `timeout_sec` only with `command`
- any other key, a wrong value type, no source or several sources is an error built with `D::Error::custom` that names the var and the key

A shared `validate_vars(&BTreeMap<String, VarSource>)` checks the name syntax and length and the `timeout_sec` range. `deserialize_vars` calls it, and so does `TemplateVars::new` (decision 5), because `DelegateConfig` has public fields and the Rust builders can fill `vars` without deserializing. `TemplateVars::new` also refuses a relative `file` path, so a path never depends on the process's working directory.

*Alternative:* a derived `#[serde(untagged)]` enum with `deny_unknown_fields`, re-checked after deserializing. The inputs the spec wants named errors for (two sources, an unknown key) never deserialize, and serde reports only "data did not match any variant", so a later pass has nothing to check.

*Alternative:* a `type = "command"` tag. It is more explicit but noisier for the common one-key form.

### 2. Paths and the profile folder are fixed at load

For file-based configs, `build_config_from_toml_value` rewrites relative `file` paths to absolute ones under `base_path` and expands `~` with `expand_tilde` (`crates/agent-core/src/path.rs`). It also records the config folder for `QMT_PROFILE_DIR`, the same way it anchors `workspace`, `repository_knowledge` and `hooks.base_dir`. For inline configs (`PromptResolution::RejectFileRefs`), a `file` var is a load error.

*Alternative:* resolving paths at session time. That needs the base path at runtime and repeats the hooks bug class where a relative path depends on the session's working directory.

### 3. Delegate vars are merged at load, and only there

When the config is built, each delegate's effective vars become the agent's vars overlaid with the delegate's own. The merged map travels on `MemberBuildSpec` (`from_delegate_config`). The quorum loader branch rejects any delegate with non-empty `vars`, naming the delegate and `[agent]`.

Nothing else inherits. A delegate that is not in the loaded config keeps only what its own description carries:
- **`querymt/agents/add` and `add_roster_member`:** `MemberSpec::check_external` refuses a local agent with non-empty `vars`, literal values included, with a new `RosterError::VarsNotAccepted { id }` next to `FilePromptPart`. `RosterError` is `#[non_exhaustive]`. `roster_error` in `agent/handle/ext_roster.rs` already maps every variant but `Build` to an invalid-params error. The `RosterError` code table in `crates/py/querymt-agent-py/src/lib.rs` gains `vars_not_accepted`.
- **`.agents` protocol members:** `from_protocol_plan` sets no vars.
- **`.agents` singleton bodies:** `compose_prompt` appends `system-prompt.md` and `agents.md` to the root's and each delegate's system parts. Before it does, `crates/agent/src/api/agent.rs` calls `TemplateVars::limit_to_parts` with the count of configured parts; `resolve_template_vars` scans only those parts and `SessionTemplateContext::resolve_params` renders the appended parts with an empty `vars` map.
- **Rust builders and `add_roster_spec`:** in-process callers may set vars on their own delegate; it does not get the agent's.

This is a security rule, not only a simplification: a client-supplied or repository-supplied prompt containing `{{ vars.token }}` must not read a var the user's config declared.

*Alternative:* merging when a member is built. Runtime-added and protocol members would then read the config's vars, which the spec forbids.

### 4. Validation gets the declared names and rejects subscripts

`validate_template(content, declared: &[&str])` adds `vars` and `vars.<name>` for each declared name to the known set. Any other `vars.*` path from `undeclared_variables(true)` is reported by name. A bare `vars` (iteration) is accepted. The signature change is a breaking public API change (see Context); the function is not kept in its old form beside the new one.

`undeclared_variables` cannot tell `vars | items` from `vars["teem"]`: both report `vars`. Subscripts are therefore found in the token stream. `validate_template` runs `minijinja::machinery::tokenize` over the template and fails on an identifier `vars` that is not preceded by `.` and is followed by `[`. The error tells the author to write `vars.<name>`.

This needs MiniJinja's `unstable_machinery` feature, enabled crate-local in `crates/agent-runtime/Cargo.toml` beside `builtins` and `serde`:
- It adds no crate; it only enables MiniJinja's `internal_debug` feature.
- It has no semver guarantee. A unit test over the token check fails if a MiniJinja update changes the tokens, and `Cargo.lock` pins the version.
- Provider plugins (wasm32-wasip1) do not depend on `querymt-agent-runtime`, so their builds do not change.

One gap stays and is documented: an alias such as `{% set v = vars %}{{ v["teem"] }}` reports a bare `vars`. It is accepted, resolves every declared var and is not typo-checked.

Call sites:
- `resolve_system_parts` and `ensure_inline_system_parts` take the declared names: the agent's names for the agent, the merged names for each delegate.
- The test in `crates/agent/src/profiles.rs` passes an empty set.

*Alternative:* a regex for `vars[` over the template source. It also matches prose outside template tags.

*Alternative:* walking the AST from `machinery::parse`. It closes the alias gap but must match every node kind of an unstable API.

### 5. Session rendering: find what's referenced, resolve it, then build and render

```mermaid
sequenceDiagram
    participant SP as SessionProvider::configure_new_session
    participant RV as resolve_template_vars (async)
    participant Src as sources (env / file / command)
    participant BT as blocking thread
    SP->>RV: (&TemplateVars, &initial_config.system, cwd, agent_id).await
    RV->>RV: parse each system string, collect vars.* refs<br/>(bare `vars` → all names, unparsable string → skipped)
    par each referenced name
        RV->>Src: read env / read file / run command
        Src-->>RV: Ok(text) or failure → warn!, name left out
    end
    RV-->>SP: BTreeMap<String, String>
    SP->>BT: spawn_blocking_in_span(builder.vars(map).build().resolve_params(...))
    BT->>BT: render with context! { …builtins…, vars => map }
    BT-->>SP: rendered LLMParams
    SP->>SP: store rendered LLMParams (unchanged)
```

- `SessionProvider` gains `template_vars: Arc<TemplateVars>`, set by a new `AgentConfigBuilder::with_template_vars`. It is set from `crates/agent/src/api/agent.rs` for the root agent and from `build_local_member` for delegates. Members with no vars keep the empty default.
- `TemplateVars` holds the declarations and the profile folder. `TemplateVars::new` runs `validate_vars` (decision 1).
- `resolve_template_vars` is a free async function in `template.rs`. `configure_new_session` awaits it before the blocking closure, so `build()` and `render` stay off the async executor as today. With no declared vars it returns at once without parsing anything.
- `SessionTemplateContextBuilder::vars(map)` takes the resolved map. `render` always passes it as `vars`, even when it is empty. A failed, unreferenced or undeclared name is then a missing key, which prints as empty text and works with `| default(...)`. Without the map, `vars.x` would be an attribute lookup on an undefined value and would fail session creation.
- Values are inserted as `Value::from(String)`, never parsed as templates, so a `{{ … }}` inside a value is printed as text.
- References are found with the same `undeclared_variables(true)` pass used for validation. A string that does not parse is skipped: unvalidated prompts exist (see Context), and `render` reports their syntax error exactly as it does today.

*Alternative:* evaluating sources lazily inside MiniJinja through a custom object, as `available_commands` does. Rendering already runs on a blocking thread, so this would not block the executor, but commands would run one after another and each would need its own blocking wait.

### 6. Running commands: an async runner with the probe's process-group kill

The `sh -c` / `cmd /C` choice in `hooks/runner.rs` moves into a shared helper that returns the program and arguments. `run_command_hook` keeps its own stdin, decoding and timeout behaviour.

The var runner uses `tokio::process::Command`:
- stdin and stderr are `Stdio::null()`; stdout is piped
- on Unix the child gets its own process group (`process_group(0)`); `kill_on_drop(true)` is a backstop on every platform
- stdout is read through `take(65_537)`; more than 65,536 bytes is a failure
- one `tokio::time::timeout(timeout_sec)` covers spawn, read and wait
- output is decoded as strict UTF-8

On a timeout or an over-cap read the runner kills before it reaps. On Unix it signals the whole group with the existing `kill_process_group` from `template.rs` and then waits for the shell; the unreaped shell keeps the group id reserved, as that function's docs explain. On Windows it kills the `cmd` process only.

A command that exits zero is not killed: processes it left in the background keep running. A command that leaves a background process holding stdout never reaches end of output, so it times out, fails and is killed with its group.

Its environment is the agent process's environment plus `QMT_PROFILE_DIR`. It runs in the session's `cwd`, otherwise in the process's working directory. That is the same fallback `SessionTemplateContextBuilder::build` uses for `{{ cwd }}`. All referenced sources are resolved together with `futures_util::future::join_all` (`futures-util` is already a dependency of the crate), so session creation waits about as long as the slowest source.

*Alternative:* `kill_on_drop(true)` alone. It kills the shell but not what the shell started, so `sleep 30 | cat` outlives its timeout.

*Alternative:* reusing `run_probe`. It polls synchronously on a blocking thread per command, decodes lossily and discards stdout on Windows. Only its group-kill approach is reused.

*Alternative:* reusing `run_command_hook` as is. It has a lossy decode, leaves orphans on timeout and writes stdin.

### 7. Value post-processing, the cap and file reads

A file source is read with the same bounds as a command:
- the path must be a regular file (`tokio::fs::metadata`); a directory, FIFO or device is a failure
- the read goes through `take(65_537)`
- a fixed 5-second `tokio::time::timeout` covers the open and the read

File and command values are decoded as strict UTF-8, checked against 65,536 bytes, and only then have trailing whitespace trimmed (`trim_end`). A value of exactly the cap plus a trailing newline therefore fails. Literal and env values are used as they are. File contents are not passed through `interpolate_env_vars`. Failures log `tracing::warn!(agent_id, var = name, error = …)`; this design adds no new event kind.

## Risks / Trade-offs

- **[Commands slow session creation]** → Only referenced vars run, sources run concurrently, timeouts are capped at 60 s, and the default is 5 s. Docs recommend short timeouts.
- **[Commands run again for every delegate session]** → A delegate inherits the agent's vars and resolves the ones its own prompts reference each time it is delegated to. A delegate can see a different value than its parent did. Caching is a non-goal; docs say so and suggest keeping command vars out of delegate prompts that do not need them.
- **[Secrets leak into prompts]** → Every env and file source is declared by name in a user-chosen config. There is no "all env vars" source, and repository content and ACP clients cannot declare or read vars. A rendered prompt goes to the provider and is also stored in the session database, and from there reaches exports and remote session sync, like the built-in `hostname` and `username` today. Docs say so.
- **[Repository text enters the system prompt]** → A command or file var can carry text an untrusted repository controls (a branch name, a conventions file in the session's directory). It lands in the system prompt, which the model trusts more than a user turn. Values are never evaluated as templates, and docs tell authors to treat such vars as untrusted input and to label them in the prompt.
- **[`${UPPER}` in a `command` is replaced at load, not by the shell]** → This already happens for hook commands. Docs tell users to write `$VAR` (no braces) when the shell should expand it.
- **[Values that change per session break provider prompt caching]** → Docs advise putting such values in a separate system part with its own cache hint, after the stable parts.
- **[`unstable_machinery` has no semver guarantee]** → Only `tokenize` and two token kinds are used, a unit test covers them, and the lock file pins the version.
- **[Aliasing `vars` skips the typo check]** → Documented in decision 4 and in the docs; it costs a resolve-all, not a wrong value.
- **[Windows leaves grandchildren running after a timeout]** → Stated in the spec and docs. Only the Unix path promises the whole tree.
- **[No shell on iOS]** → `querymt-mobile-ffi` builds unchanged; a `command` var fails to start there and stays undefined.
- **[Moving the spawn helper changes hook behaviour]** → Only the program and argument choice moves. Hook decoding, stdin and timeout behaviour stay as they are, and the existing `hooks/runner.rs` and `hooks/tests.rs` tests cover them.

## Migration Plan

No data migration is needed. Configs without `vars` behave as before. Rust callers of `validate_template` add a second argument (`&[]` keeps today's behaviour). Rollback means removing the `vars` keys from configs before downgrading, because older builds reject the unknown key (`deny_unknown_fields`).
