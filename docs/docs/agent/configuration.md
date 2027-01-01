# QueryMT Agent - Configuration Guide

This guide covers the TOML configuration format for QueryMT Agent. Configuration can be loaded from files or specified inline.

## Configuration Overview

Agent configuration is defined in TOML format with the following structure:

```toml
# Single agent configuration
[agent]
provider = "anthropic"
model = "claude-sonnet-4-5-20250929"
# ... agent settings

# Optional MCP servers
[[mcp]]
name = "github"
transport = "stdio"
command = "npx"
args = ["@modelcontextprotocol/server-github"]

# Optional middleware
[[middleware]]
type = "limits"
max_steps = 200

# Optional mesh configuration
[mesh]
enabled = true
```

## Application configuration for global services

When `qmtcode` starts serving, it reads `config.toml` once from the first
nonblank directory among `QMT_CONFIG_DIR` and `QMT_HOME`, or from `~/.qmt`
if neither is set. This is separate from profile files, including an explicit
profile given on the command line. One-shot commands such as `--list-profiles`
do not load it. `qmtcode` does not write or watch this file; restart it to apply
changes. A file already at this path may now take effect.

Only `[services]` is defined here. Each `[services.<name>]` table configures a
service registered in the application; a file cannot register new services.

| Configuration for a registered service | Result |
| --- | --- |
| No section | Disabled |
| Table with `enable` omitted or `enable = true` | Validate settings and start the service |
| Table with `enable = false` | Disabled; skip validation and startup |
| Non-table entry, non-boolean `enable`, or validation or startup error | Log the failure and mark only that service as `error` |

The activation key is `enable`, **not** `enabled`. The registry passes all other
keys through unchanged, including `enabled` and any nested `enable` keys.

A missing or empty file is normal. If the file cannot be read, is invalid TOML,
or has a non-table `services` value, `qmtcode` logs the problem and continues
serving with all global services disabled. Unknown service names are logged
and ignored. Other top-level tables do not configure services.

### Session titles

The `session_title` service writes titles for sessions. One model serves the
sessions of all profiles; a profile cannot set its own.

!!! warning "What is sent to the title model"

    Turning this on sends the beginning of **every** eligible session to the
    title model, also from profiles that you keep on local models on purpose.
    **Regenerate title** sends recent visible text of that session. Choose a
    local title model if this text must not leave your machine.

Add this to `~/.qmt/config.toml` (or the directory described above) and restart
`qmtcode`:

```toml
[services.session_title]
provider = "anthropic"
model = "claude-haiku-5-5"
# Optional: low, medium, high or max. Omit it for the model's default.
# reasoning_effort = "low"
```

`provider` is a provider that `qmtcode` can already use, with its usual key or
login. The chat model or a mesh peer is never used instead.

A new session gets one attempt, in the background, after its first turn with
text that completes. Delegated, forked and scheduled sessions get none. Neither
do conversations from before you turned the service on, even if you continue
them; use **Regenerate title** there. A failed attempt is not repeated. A
request contains at most 4,096 characters of your prompts and the final answers.
It contains no attachments, tool data or reasoning. A prompt made by a slash
command counts with its expanded text. The cost is recorded for the session,
apart from its chat turns.

A title that you set yourself always wins. **Regenerate title** then keeps yours
and saves the new one below it; **Reset to default** shows it.

To turn the service off, remove the section or add `enable = false`, and restart.
Titles that exist are kept. An invalid section, such as one with a missing `model`
or the key `enabled`, turns off only this service and is logged. If a request
fails or takes more than 15 seconds, the title stays as it was.

### Speech

Speech is off unless configured in the application's `config.toml`. Configure
transcription, synthesis, or both. The targets apply to all profiles, and a
profile reload does not change them. Restart `qmtcode` after editing this file.

```toml
[services.speech.transcription]
provider = "izwi"
model = "Qwen3-ASR-0.6B"

[services.speech.synthesis]
provider = "izwi"
model = "Qwen3-TTS-12Hz-0.6B-Base-4bit"
```

Both directions require a provider binding and an explicit model. Transcription
requires a native provider implementing STT; it was tested with Izwi. HTTP
transcription is not supported yet. Synthesis uses the configured provider, which
can be remote, and accepts an optional `voice` preset. Remove the section or set
`enable = false` under `[services.speech]` to disable both directions.

## Loading Configuration

### From File

```rust
use querymt_agent::prelude::*;

let agent = from_config("path/to/config.toml").await?;
```

### From String

```rust
let config = r#"
[agent]
provider = "anthropic"
model = "claude-sonnet-4-5-20250929"
"#;

let agent = from_config(ConfigSource::Toml(config.to_string())).await?;
```

### Embedded Configuration

The `qmtcode` example uses embedded configuration:

```rust
const EMBEDDED_CONFIG: &str = include_str!("confs/single_coder.toml");
let agent = from_config(ConfigSource::Toml(EMBEDDED_CONFIG.to_string())).await?;
```

## Single Agent Configuration

### Agent Settings

```toml
[agent]
# LLM Provider and Model
provider = "anthropic"              # Required: provider name
model = "claude-sonnet-4-5-20250929"  # Required: model identifier
api_key = "${ANTHROPIC_API_KEY}"    # Optional: API key (env var interpolation)

# Working directory
cwd = "."                           # Optional: workspace directory

# Tools to enable
tools = [
    "read_tool", "edit", "write_file",
    "shell", "glob", "search_text",
    "create_task", "todowrite", "todoread",
    "question", "web_fetch"
]

# System prompt (can be string or array of parts)
system = "You are a helpful coding assistant."

# Or use file references:
system = [
    { file = "prompts/default_system.txt" },
    { file = "prompts/code_meta.jinja2" }
]

# Or mixed inline and file:
system = [
    "You are a helpful coding assistant.",
    { file = "prompts/code_meta.jinja2" }
]

# Parameters passed to the LLM provider
[agent.parameters]
temperature = 0.7
max_tokens = 4096

# Tools that need the user's approval (see "Tool approval" below)
[agent.permissions]
ask = ["edit", "write_file", "shell"]
```

For reusable system-prefix annotations, TTL behavior, and provider limitations,
see [Prompt Cache Hints](../core/providers.md#prompt-cache-hints).

### Execution Policy

```toml
[agent.execution]
max_stop_hook_continuations = 1   # Stop-hook continuations allowed per turn (0 = advisory only)
run_objective = false             # Send the rendered run objective with each model request

# Tool output truncation (Layer 1)
[agent.execution.tool_output]
max_lines = 2000          # Maximum lines before truncation
max_bytes = 51200         # Maximum bytes before truncation (50 KB)
overflow_storage = "temp_dir"  # discard | temp_dir | data_dir

# Pruning (Layer 2) - runs after every turn
[agent.execution.pruning]
enabled = true            # Enable/disable pruning
protect_tokens = 40000    # Tokens of recent output to protect
minimum_tokens = 20000    # Minimum tokens to clear before pruning
protected_tools = ["skill"]  # Tools never to prune

# AI Compaction (Layer 3) - runs on context overflow
[agent.execution.compaction]
auto = true               # Enable automatic compaction
# The compaction request is sent to this provider and model, and is recorded and
# priced for them. Unset keys are the session's: `model` alone is that model on
# the session's provider (and mesh node); `provider` needs a `model`, because
# the session's model belongs to another provider (a `provider` without a
# `model` is refused when the configuration loads). A target built separately
# from the session's does not carry the session's own settings (system prompt,
# reasoning effort, local-model options); a target that names the session's own
# provider and model reuses the session's provider, so its settings apply.
provider = "anthropic"    # Optional: different provider for compaction
model = "claude-haiku"    # Optional: cheaper model for compaction

# Governs summaries the agent rejects (empty, refused or cut off): the number of
# retries, the wait before the first one and its multiplier. It does not govern
# provider errors; those use [agent.execution.rate_limit] below.
[agent.execution.compaction.retry]
max_retries = 3
initial_backoff_ms = 1000
backoff_multiplier = 2.0

# Compaction is a paid request. Every attempt (including a retry after a
# rejected or empty summary, or after a provider error) is recorded in the
# session's cost accounting under the "compaction" purpose, charged to the
# cycle that triggered it. See "Cost accounting" in api_reference.md.

# Snapshot backend (undo/redo support)
[agent.execution.snapshot]
backend = "git"           # "git" or "none"
# max_snapshots = 100     # Optional: keep at most this many snapshots (>= 1)
# max_age_days = 30       # Optional: prune snapshots older than this (>= 1)

# Rate limit retry configuration
[agent.execution.rate_limit]
max_retries = 3
default_wait_secs = 60
transport_wait_secs = 10  # 0..=300; base wait after a failure the provider never answered
backoff_multiplier = 2.0

# Prompt cache
[agent.execution.prompt_cache]
ttl_secs = 0              # 0..=86400; 0 keeps the provider's default cache lifetime
```

`default_wait_secs` is the base wait before retrying a failure the provider
answered (overloaded, rate limited, a 5xx status) when it supplied no delay of
its own. A delay the provider does supply (`Retry-After`, `retry-after-ms`,
`x-ratelimit-reset-requests`, or a delay named in the error message) is used
instead, capped at `max_wait_secs`.

`transport_wait_secs` is the base wait for failures where no answer arrived:
connection refused or reset, DNS failure, a timeout, or a response stream that
broke or could not be decoded. These carry no delay hint and are usually brief,
so they do not wait the 60 seconds. With the defaults the retries wait about 10
seconds and then about 20 (`backoff_multiplier`), and the attempts are counted
against `max_retries` together with the other failures. `0` retries at once. A
value outside `0..=300`, or one that is not an integer, fails the load with an
error naming `transport_wait_secs`.

After an automatic compaction (`auto = true`, on the context threshold) the run
stores a continuation notice, a user message part with source `compaction`, before
its next model request. It tells the model that the summary is a handoff from the
earlier part of the run, not a message from the user, and to continue the task from
it. It is stored in the same user message as any other notice queued for that
request (a mode reminder, or a Stop-hook reason that had not been sent yet), so the
request ends with a user turn on every provider, including models that reject a
request ending on an assistant message. Restored repository cards stay in their own
user message directly after the summary. A manual `/compact` stores no continuation
notice: the next prompt is the user turn.

The compaction request follows the same rules as a model request when the
provider fails. A provider error is retried only if it can succeed on a second
try (an overloaded or rate-limited provider, a 5xx status, a lost connection),
after the wait described above, for at most `max(1, rate_limit.max_retries)`
requests in total (a `max_retries` of `0` still sends the first request), and clients receive the same retry notices as for a model request. A
rejected credential or an invalid request fails the compaction after that one
request. A request that times out is not retried, because the remote side may
still be working on it, and a cancelled run stops waiting to retry.
`[agent.execution.compaction.retry]` applies only to a reply that is not a usable
summary (empty, refused or cut off), and each of those attempts has its own
provider retries. In the worst case, where retryable provider errors and
rejected summaries alternate, one compaction sends
`(compaction.retry.max_retries + 1) × max(1, rate_limit.max_retries)` requests: 12 with
the defaults (it was 4). Every request is recorded in the cost accounting. If you
set `compaction.retry.max_retries = 0` to make compaction fail fast, a provider
error is now still retried, by `rate_limit`.

`ttl_secs` is the cache lifetime that the agent's default cache hints (the
first and last system section and the last two messages) request. It is capped
at the longest lifetime the provider offers (3600 for Anthropic, 1800 for OpenAI
Responses), and the provider rounds it up to one it supports (Anthropic: up to
300 gives 5 minutes, more gives 1 hour; OpenAI Responses: 30 minutes). `0`, the
default, requests no lifetime, so the provider's own default applies. A provider
that offers no choice of lifetime ignores the setting. Hints you set yourself
with `cache = { ephemeral = { ttl_seconds = ... } }` keep their own lifetime.
Anthropic bills a 1-hour cache write at twice the input price against 1.25 times
for 5 minutes, so a longer lifetime pays off only when you often pause for 5 to
60 minutes. Use `qmt.cache.prefix_change` and `qmt.cache.idle_secs` to see how
often that happens. A value outside `0..=86400`, one that is not an integer, or
an unknown key in the table fails the load with an error naming the key.

#### Snapshot scope and retention

Every file inside the snapshot scope is captured, whatever its size. The scope
is decided by path:

- `.gitignore` files are honoured, also in workspaces that are not git
  repositories.
- `.ignore` files are honoured. Use one to opt heavy paths (model weights,
  datasets) out of undo, for example `*.gguf`.
- `.git/info/exclude` is honoured. Global git excludes are not.
- Files and directories whose name starts with `.` are never captured.

Undo reverts whole turns: undoing to a message inside a turn (for example a
steering message) is refused, so undo to that turn's prompt instead.

Undo and redo leave a path alone only if it is outside the scope in both
snapshots involved. Editing an ignore file during a session moves paths in or
out of scope, and adding an ignore rule does not protect a file that an older
snapshot already captured: undo or redo can still restore or delete it. An undo
that would overwrite such a file, with no snapshot to redo it from, is refused.

Files of 16 MiB or more are stored uncompressed. A warning is logged when a file
of 64 MiB or more enters snapshots, and once per process when a workspace's
snapshot store reaches 5 GiB; both point to `.ignore`.

`max_snapshots` and `max_age_days` are unset by default, which means **no
snapshot is ever deleted**. Setting either key enables garbage collection after
each turn:

- Pruning applies to the whole workspace, which all sessions and delegates in
  it share. A busy workspace can therefore prune a live session's early turns.
- Content referenced only by pruned snapshots is deleted from disk once 10 or
  more snapshots are pruned.
- Undo or redo that needs a pruned snapshot fails before any file changes, and a
  failed redo keeps its frame.
- An undo that fails part-way keeps its message history and records a recovery
  frame, so redo can restore the state before the undo. Sending a new prompt
  discards that frame (redo could overwrite the prompt's work), and the failed
  undo never deletes history.
- `0` is rejected at load time. In JSON, `null` leaves the key unset.

### Skills Configuration

```toml
[agent.skills]
enabled = true
include_external = true   # Check Claude Code, agents conventions paths
paths = ["./skills"]      # Custom skill search paths
urls = []                 # Remote skill URLs (future)
mcp = true                # Offer skills published by connected MCP servers
nested_depth = 4          # Levels below a project .agents/skills that may hold a skill (1-16)

[agent.skills.permissions]
"internal-*" = "deny"     # local skills: exact name or prefix wildcard
"docs.*" = "allow"        # skills of the MCP server "docs"
"ops.runbook" = "ask"
```

#### Local skill discovery

Local skills are read from the global folders, the project folders and the configured `paths`. The same rules apply to every one of them:

- **Links are followed.** A skill folder, or a category folder holding skills, that is a symbolic link is offered wherever the link points, including outside the workspace. Supporting files of a linked skill are read from the link target and must stay inside it. A broken link (including a source folder whose link target was removed) or a link loop is reported as a skill problem and does not hide the other skills of the folder. A definition file must be a regular file of at most 1 MiB; anything else is reported as a problem. A `SKILL.md` placed directly in a global or project source folder is not a skill; skills are directories below the source folder. A `paths` entry is the exception: it may be a folder of skills or a single skill folder (one that contains `SKILL.md`), and skill folders below it are offered too.
- **Ignore files do not apply.** `.gitignore`, `.ignore` and global excludes are not consulted, so a skill folder that version control ignores is still offered. To keep a skill out of the listing, set `enabled: false` in its frontmatter (honored in `.agents/skills` folders only) or remove it from the folder. A `deny` permission rule only blocks loading; the skill stays listed.
- **`nested_depth`.** Path `agent.skills.nested_depth` (also the `skills` table of a `[[delegates]]` entry and the deprecated `[planner.skills]`). Integer, default `4`, range `1` to `16`; `1` means direct children only. It sets how many directory levels below a project `.agents/skills` folder may hold a skill directory, so with the default `.agents/skills/a/b/c/review/SKILL.md` is offered and `.agents/skills/a/b/c/d/review/SKILL.md` is not. Every other source accepts direct children only. A value outside the range, or one that is not an integer, fails configuration loading with an error that names `nested_depth`.
- **Problems.** A refresh fails only when a source folder itself cannot be read; the previous skill set stays in place then. An entry that cannot be read, a malformed definition and a duplicate ID are recorded as problems and excluded.

#### Skill problem notices

Every problem the scan records (path, source folder, kind, message) is kept per workspace and refreshed with the skill list. The agent announces them to the client as an ACP `notice` session update, once per session and problem set:

- **When.** Before a model request in which the `skill` tool is offered, when the workspace's problems differ from the list last announced to that session. The first request of a session with problems announces them; later requests announce only a changed list. A session that was never told about a problem gets nothing when there are none. After an announcement, a list that became empty is announced once with severity `info` and an empty array, so a client can clear what it shows.
- **Who.** Only clients that advertise notice support (`clientCapabilities.session.notices`). The notice is live only: it is not stored in the session history and a loaded session does not replay it. A client that connects later, or does not advertise notices, is not told; the problems are still in the log, and `SkillCatalog::problems` returns them to Rust callers.
- **Text.** Severity `warning` for a non-empty list. The title states the number (`2 skill problems`; `Skill problems resolved` for an empty list). The description lists at most 10 problems, one per line as `<path>: <message>`, followed by `and N more` when there are more.
- **Metadata.** `_meta.querymt.skillProblems` always holds the complete list, even when the description is shortened. Each item is an object with the string fields `path`, `source`, `kind` and `message`. `kind` is one of `source_unreadable`, `entry_unreadable`, `broken_link`, `link_loop`, `duplicate_definition`, `invalid_definition` and `duplicate_id`.

```json
{
  "sessionUpdate": "notice",
  "severity": "warning",
  "title": "1 skill problem",
  "description": "/ws/.agents/skills/shared: broken link",
  "_meta": {
    "querymt": {
      "skillProblems": [
        {
          "path": "/ws/.agents/skills/shared",
          "source": "/ws/.agents/skills",
          "kind": "broken_link",
          "message": "broken link"
        }
      ]
    }
  }
}
```

The runtime carries the list in the live-only event `AgentEventKind::SkillProblemsChanged` (`skill_problems_changed`, with a `problems` array of the same four fields), which is never written to the session journal.

#### Skills from MCP servers

An MCP server that declares the MCP Skills extension (`io.modelcontextprotocol/skills`) publishes skills that appear in the `skill` tool next to local skills. Set `mcp = false` to hide and refuse all of them.

- **IDs.** A server skill is listed and loaded as `<server>.<name>`, for example `docs.release-notes`. A local skill with the same ID wins and the server skill is dropped (one warning is logged).
- **Server names.** A server whose name contains a `.` offers no skills (a warning is logged); its tools are unaffected. Skill names must follow the Agent Skills naming rules (lowercase letters, digits and single hyphens, at most 64 characters, so never a `.`); other entries are ignored and a warning is logged.
- **Visibility.** Server skills follow the tool configuration: they are hidden when the agent runs built-in tools only (a restricted `tools` list with no MCP selectors and no attached servers), when `skill` is not admitted by `tools`, when the allowlist lacks `server.*`, or when the denylist contains `server.*` or the bare server name.
- **Listing text.** Descriptions from servers are reduced to one line of at most 1024 characters.
- **Refresh.** The list follows `resources/list_changed` notifications. If a skill is requested that is not listed, the server's list is fetched once more before failing.
- **Verification.** Loading re-fetches the skill entry, checks the `SKILL.md` size and `sha256` digest against its manifest, and requires the frontmatter name to match. `SKILL.md` and each supporting file are limited to 256 KiB. Skills declared `"dynamic"` have no digests and are only bounded by the size limit.
- **Output.** Skill output is wrapped in `<skill_content>`; skill text cannot close the wrapper (the literal tags are escaped). Server skills report `<source>mcp:<server></source>` and list the relative file names the `file` argument accepts.

The `skill` tool takes an optional `file` argument, a path relative to the skill root, to read a supporting file instead of the skill. Paths that are empty, absolute, scheme-qualified, contain `?`, `#`, a backslash, a `.` or `..` segment (also percent-encoded) or an encoded separator are rejected. Local files must stay inside the skill directory (symlink escapes are rejected). For an MCP skill with a manifest only listed files can be read, and each is verified; `file` uses the same permission as the skill.

#### Skill permissions

Permissions apply when a skill is loaded, not when it is listed. A pattern is an exact ID or a prefix ending in `*`. The longest matching prefix wins, so `"team-secret-*" = "deny"` overrides `"team-*" = "allow"`. For local skills, an unmatched name falls back to `"*"`, then `allow`.

Server skills are untrusted content, so they default to **ask**:

- `"docs.*" = "allow"` (or an exact `"docs.release-notes"`) admits them without a prompt; `"docs.*" = "deny"` blocks them.
- `"*" = "allow"` or `"*" = "ask"` does **not** admit server skills; they still prompt. Only `"*" = "deny"` applies to them, so locking down all skills also locks down server skills.
- The prompt names the server and the skill. Each tool call has its own prompt, so parallel loads of the same skill do not collide.
- The prompt offers **Allow**, **Allow for this session** and **Deny**. "Allow for this session" is remembered per skill ID and per session: later loads of that skill, and reads of its supporting files, run without a prompt. It does not cover other skills of the same server, other sessions or delegate sessions, and it ends with the session. "Allow" and "Deny" apply to one load only. Use `"docs.*" = "allow"` to admit a whole server.
- `deny` always wins, even over a session allow.
- A `file` path that can never be valid (for example `../secrets.env`) fails without a prompt. A well-formed file that the MCP skill does not list still prompts first and fails after approval.
- An approval raised in a delegated session, including one in an `.agents` delegation target (see [dotagents](dotagents.md)), is delivered to the client that owns the parent session, and the answer resumes the delegated turn. With no client attached it waits, so unattended runs should configure `allow` patterns.

### Hooks Configuration

Hooks run configured local commands at specific agent lifecycle points. They are configured directly in `[agent.hooks]`, which makes them a natural fit for profiles.

```toml
[agent.hooks]
enabled = true

[[agent.hooks.pre_tool_use]]
matcher = "^shell$"

[[agent.hooks.pre_tool_use.hooks]]
type = "command"
command = "sh ./hooks/check-shell.sh"
timeout_sec = 5
status_message = "Checking shell command"

[[agent.hooks.pre_compaction]]

[[agent.hooks.pre_compaction.hooks]]
type = "command"
command = "sh ./hooks/check-compaction.sh"
timeout_sec = 5

[[agent.hooks.pre_delegation]]
matcher = "^coder$"

[[agent.hooks.pre_delegation.hooks]]
type = "command"
command = "sh ./hooks/check-delegation.sh"
timeout_sec = 5

[[agent.hooks.stop]]

[[agent.hooks.stop.hooks]]
type = "command"
command = "sh ./hooks/stop-verify.sh"
timeout_sec = 5
```

Hook commands receive JSON on stdin and return JSON on stdout. Supported events now include compaction hooks and delegation hooks in addition to tool, prompt, session, permission, and stop hooks. See the [Hooks Guide](hooks.md) for the full event list, schema files, and `stop` continuation behavior.

### Workspace (Git worktree) Configuration

Managed Git worktree isolation is disabled by default. Enabling it only makes
isolation *available*; sessions still run locally unless they explicitly ask
for a worktree.

```toml
[agent.workspace]
enabled = true             # default false
storage_root = "~/.qmt/worktrees"   # default; relative paths resolve against this file
baseline = "commit"        # "commit" (default) | "current_working_tree"

[agent.workspace.gc]
after_integration = false  # default false: collect after every integration
retain_refs_days = 30      # default 30, 0..=3650: keep refs of removed worktrees this long
```

`baseline` is a default for explicitly requested top-level isolation that does
not choose its own baseline. Invalid settings (unusable `storage_root`, a
backend without a workspace repository) fail when the agent is built.
`[agent.workspace.gc]` defaults to `after_integration = false` and
`retain_refs_days = 30`; a `retain_refs_days` outside 0 to 3650 fails the load,
and `[quorum.workspace.gc]` takes the same keys; see
[Cleaning up worktrees](worktrees.md#cleaning-up-worktrees). See
[Git Worktree Workspaces](worktrees.md) for requesting isolation, the error
codes, and the Rust/Python APIs.

### Delegates and delegation settings

An `[agent]` configuration can list the agents its root may delegate to, and tune how delegations run. See [Delegation](delegation.md) for how delegation works.

```toml
[agent]
provider = "anthropic"
model = "claude-sonnet-4-5-20250929"
tools = ["delegate", "read_tool", "shell"]   # delegation needs `delegate` (or an empty `tools`)
snapshot_policy = "diff"                     # "none" | "metadata" | "diff"

[agent.delegation]
wait_policy = "any"          # "any" | "all"
wait_timeout_secs = 600
cancel_grace_secs = 5
max_parallel = 5
verification = false

[agent.delegation.summary]   # optional
provider = "anthropic"
model = "claude-haiku"

[[delegates]]
id = "coder"
provider = "anthropic"
model = "claude-sonnet-4-5-20250929"
description = "Coder agent that implements changes"
tools = ["edit", "write_file", "shell", "read_tool"]
```

| Key | Type | Default | Limits |
|---|---|---|---|
| `[agent] snapshot_policy` | string | `"diff"` | `"none"`, `"metadata"` or `"diff"`; anything else fails loading. The root and every delegate use it. |
| `[agent.delegation] wait_policy` | string | `"any"` | `"any"` continues when the first delegation completes, `"all"` waits for all. |
| `wait_timeout_secs` | integer | `600` | Zero or more, in seconds. The longest a running delegate may stay silent before its delegation is cancelled, under both wait policies. Every event of the delegate's session restarts the clock; time spent waiting for the user to answer a permission request or question does not count. `0` turns the limit off. The cancellation reason names this key and the delegate's last event. |
| `cancel_grace_secs` | integer | `5` | Zero or more, in seconds. How long a cancelled delegation may take to stop before it is cut off; it is reported cancelled either way, unless it completed first. |
| `max_parallel` | integer | `5` | At least 1; `0` fails loading. The delegations one parent session may run at once, per session and not per runtime or profile: sessions never wait for each other's delegations, and a delegate that delegates counts as its own parent session. |
| `verification` | boolean | `false` | Run the verification pass after a delegation completes. |
| `[agent.delegation.summary]` | table | absent (no planning summary) | Keys `provider` and `model` (required), `api_key`, `enabled` (default `true`), `max_tokens` (default 2000), `timeout_secs` (default 30), `min_history_tokens` (default 2000). |
| `[[delegates]]` | array of tables | empty | The keys of a delegate below. Each entry becomes a roster member with origin `config`. |

An unknown key in any of these tables, an invalid value, a duplicate delegate `id`, a delegate with `peer` while `[mesh]` is not enabled, a delegate with `isolation = "isolated"` while `[agent.workspace] enabled` is false, and a delegate whose `tools` list selects a `repo_knowledge_*` tool while `[agent.repository_knowledge] enabled` is not `true` all fail loading with an error naming the key or delegate. The `[quorum]` shape fails the same way for `[quorum.repository_knowledge] enabled`.

A delegate takes `id`, `provider`, `model`, `api_key`, `description`, `capabilities`, `tools`, `mode`, `system`, `parameters`, `mcp`, `middleware`, `execution`, `skills`, `permissions`, `hooks`, `peer`, `isolation`, `vars` and `repository_knowledge`. `system` file references resolve against the configuration file's directory.

`hooks` has the same keys and validation as `[agent.hooks]` (see [Hooks](hooks.md#delegate-hooks)); an invalid entry fails loading with an error naming the delegate. Every session of the delegate runs them, in the session's working directory, so an isolated delegate's hooks run in its worktree. A delegate does not run the root's `[agent.hooks]`, and a delegate without `hooks` runs none. `querymt/agents/add` refuses `hooks`:

```toml
[[delegates]]
id = "coder"
provider = "anthropic"
model = "claude-sonnet-4-5"
tools = ["shell", "edit"]

[[delegates.hooks.pre_tool_use]]
matcher = "^shell$"

[[delegates.hooks.pre_tool_use.hooks]]
type = "command"
command = "sh \"$QMT_PROFILE_DIR/hooks/check-shell.sh\""
```

`repo_knowledge_query`, `repo_knowledge_get`, `repo_knowledge_list` and `repo_knowledge_stats` are valid in a delegate's `tools` when repository knowledge is enabled for the runtime (see [Repository Knowledge](repository_knowledge.md#delegates)). The optional `[delegates.repository_knowledge.delivery]` table overrides the automatic delivery of `[agent.repository_knowledge.delivery]` (`[quorum.repository_knowledge.delivery]` in a `[quorum]` configuration) for that delegate:

```toml
[[delegates]]
id = "explorer"
provider = "anthropic"
model = "claude-haiku-4-5"
tools = ["read_tool", "repo_knowledge_query", "repo_knowledge_get"]

[delegates.repository_knowledge.delivery]
orientation = true
index_context = false
max_cards = 1
max_tokens = 400
max_bytes = 2048
```

| Key | Type | Default | Limits |
|---|---|---|---|
| `[delegates.repository_knowledge.delivery] orientation` | boolean | inherits `[agent.repository_knowledge.delivery]` | Prompt-triggered orientation cards for this delegate's sessions. |
| `index_context` | boolean | inherits `[agent.repository_knowledge.delivery]` | Knowledge-for-path context after this delegate's `index` calls. |
| `max_cards` | integer | inherits `[agent.repository_knowledge.delivery]` | Zero or more; capped at 4 cards per turn. |
| `max_tokens` | integer | inherits `[agent.repository_knowledge.delivery]` | Zero or more; capped at 2000 estimated tokens per turn. |
| `max_bytes` | integer | inherits `[agent.repository_knowledge.delivery]` | Zero or more; capped at 16384 bytes per turn. |

A key that is set replaces the profile's value; an absent key inherits it. `[delegates.repository_knowledge]` has no other key: `enabled`, `root`, `allowed_roots` and the limits stay profile-wide, so an unknown key, a value of the wrong type or a negative integer fails loading with an error naming the key. The override has no effect while repository knowledge is not enabled, and never adds a repository tool to `tools`.

### Template variables (`[agent.vars]`)

System prompt templates can use values you declare yourself, read as `{{ vars.<name> }}`. See [Profiles](profiles.md#template-variables) for the template syntax.

```toml
[agent]
provider = "anthropic"
model = "claude-sonnet-4-5-20250929"
system = [
  "Team: {{ vars.team }}. Jira project: {{ vars.jira }}.",
  "Branch: {{ vars.branch | default('unknown') }}",
]

[agent.vars]
team = "platform"                                              # literal text
jira = { env = "JIRA_PROJECT", default = "PLAT" }              # environment variable
conventions = { file = "prompts/conventions.md" }              # file, next to this config
branch = { command = "git branch --show-current", timeout_sec = 2 }  # shell command
```

Each value is one of:

| Source | Form | Value |
|---|---|---|
| literal | `name = "text"` | The text as written. |
| environment | `{ env = "NAME", default = "text" }` | `NAME` from the agent process's environment when the session is created; `default` is optional. |
| file | `{ file = "path" }` | The file's content, read when the session is created. A relative path resolves against the folder of the config file; a leading `~` is the home folder. |
| command | `{ command = "cmd", timeout_sec = 5 }` | Standard output of `cmd`, run through the platform shell (`sh -c`, `cmd /C` on Windows) in the session's working directory (the agent process's directory when the session has none). `timeout_sec` is optional, defaults to 5 and must be 1 to 60. The environment is the agent's plus `QMT_PROFILE_DIR`, the config file's folder. Standard error is ignored. |

Rules:

- A name matches `[A-Za-z_][A-Za-z0-9_]*` and has at most 64 characters. A table with none or several of `env`, `file`, `command`, an unknown key, `default` without `env`, `timeout_sec` without `command`, or a `timeout_sec` outside 1 to 60 fails loading with an error naming the variable.
- Values are resolved when a session is created, only for the names its system prompts reference (iterating `vars` resolves all of them), and each at most once. The rendered prompt stays fixed for the session; the next session, including every delegate session, resolves again. There is no cache between sessions.
- Values from files and commands must be UTF-8 and at most 65,536 bytes, measured before trailing whitespace is removed; the trailing whitespace is then removed. A file source must be a regular file and is read within 5 seconds.
- A source that fails (unset `env` without `default`, unreadable or non-regular file, command that cannot start, exits non-zero, times out or prints too much, non-UTF-8 content, value over the cap) leaves the variable undefined and logs a warning naming it. Session creation goes on. Write `{{ vars.x | default("...") }}` to give a template a fallback.
- Values are inserted as plain text. `{{ ... }}` in a value is not evaluated, and `${VAR}` in a file or command output is not interpolated.
- A command that times out or prints more than the cap is killed. On Unix every process it started is killed with it; on Windows only the shell process is. iOS has no shell, so a `command` var never starts there and stays undefined.
- Loading checks every `vars.<name>` in the system prompts against the declared names, and rejects `vars["name"]` subscripts. A `file` var needs a config file: it is a load error in a config loaded from an inline TOML string.
- `${UPPER_CASE}` in the TOML (including in `command` and literal values) is replaced when the config is loaded, as everywhere else in the file. Write `$VAR` (no braces) when the shell should expand it. Var files are not interpolated.

`[[delegates]]` entries accept `vars` with the same shape. A delegate sees the agent's vars together with its own, and its own win on a name clash. Only `[[delegates]]` entries of the loaded config inherit: `.agents` profiles, repository-discovered agents and agents added at runtime through `querymt/agents/add` see no vars (nor do the `.agents/system-prompt.md` and `agents.md` bodies appended to a configured agent's prompt), and `agents/add` refuses an agent that declares `vars`. The deprecated `[quorum]` / `[planner]` shape does not support `vars`.

**Trust model.** Only the config or profile you choose declares vars, with the same trust as hook commands. There is no "all environment variables" source: expose a secret only by naming it, and note that a rendered prompt goes to the provider and is stored in the session database (and so reaches exports and session sync). A value read from a file or command in the session's directory (a branch name, a conventions file) can carry text a repository controls: treat it as untrusted input and label it in the prompt. Values that change from session to session defeat provider prompt caching for the system parts that contain them: put them in a separate system part after the stable parts, with its own `cache` hint. A command var also runs again for every delegate session that references it, so keep command vars out of delegate prompts that do not need them.

## MCP Servers

MCP (Model Context Protocol) servers extend agent capabilities:

```toml
# Stdio transport
[[mcp]]
name = "filesystem"
transport = "stdio"
command = "npx"
args = ["@modelcontextprotocol/server-filesystem", "/path/to/workspace"]
env = { SOME_VAR = "value" }

# HTTP transport
[[mcp]]
name = "context7"
transport = "http"
url = "https://mcp.context7.com/mcp"
headers = { AUTHORIZATION = "Bearer ${CONTEXT7_API_KEY}" }
```

### OAuth for HTTP MCP servers

HTTP servers declared here can authorize with OAuth 2.1 (discovery, PKCE,
dynamic client registration unless `client_id` is set, automatic refresh):

```toml
[[mcp]]
name = "linear"
transport = "http"
url = "https://mcp.linear.app/mcp"
auth = { type = "oauth", scopes = ["read"] }
# auth = { type = "oauth", client_id = "my-client-id", redirect_port = 47821 }
```

- **Scope:** OAuth applies only to servers declared in the agent configuration.
  A client-supplied server that asks for OAuth without a matching name and URL
  fails to connect; one that overrides a configured OAuth server with a
  different URL connects without OAuth. OAuth cannot be combined with
  `socket_path` or an `Authorization` header.
- **Login:** use the `_querymt/auth/*` extension methods (`start`, `complete`,
  `status`, `logout`) with the provider id `mcp:<server name>`, for example
  `mcp:linear`. Servers are offered from the agent configuration, every profile
  (its `[[mcp]]` entries, delegate `mcp` entries and `.agents/mcp.json`
  servers) and the running profile runtimes, so a server declared only in a
  profile can be logged into before any session uses it. A name declared with
  different settings by several sources is refused with an `invalid_params`
  error naming the sources; credentials are stored per name, so make the
  declarations agree or rename one. Login flows are scoped to the client that started them. The
  loopback redirect URI is `http://127.0.0.1:<redirect_port>/callback`; the
  default port is `47821`. Register that URI when using a fixed `client_id`.
- **Strict scopes:** authorization servers may grant more than was requested.
  With `strict_scopes = true` (requires `scopes`), a login or refresh whose
  token carries any scope beyond `scopes` (and `offline_access`) is not stored,
  and stored credentials with a wider grant are not used to connect. The grant
  is read from the token response `scope` and, for JWT access tokens, the
  `scope`/`scp` claim. Example: `auth = { type = "oauth", scopes = ["mcp.read"], strict_scopes = true }`.
- **`.agents/mcp.json`:** an HTTP entry may carry the same `auth` object, e.g.
  `"auth": {"type": "oauth", "scopes": ["read"]}`.
- **Storage:** tokens are kept in the secret store under `mcp-oauth:<server>`,
  bound to the server URL, and never written to config, logs, events, or
  session history.
- **Without a login:** the server is skipped, the session starts with the
  remaining servers, and clients receive a `querymt/session/mcpAuthRequired`
  notification (also the transient `McpServerAuthRequired` event) naming the
  provider id. The same entry is in `_meta.querymt.skippedMcpServers` of the
  session response and carries a `kind`: `auth_required` (no usable
  credentials), `auth_unavailable` (authorization could not be checked, with
  the error) or, for a server a client supplied, `connect_failed`. A payload
  without `kind` means `auth_required`.
- **Connection failures:** a server a client supplied in `mcpServers` that
  passes validation but fails to connect (process does not start, handshake or
  tool listing fails) is skipped the same way with kind `connect_failed` and
  the error text, instead of failing session setup. It must finish connecting
  and listing its tools within 60 seconds (fixed, not configurable); after
  that the attempt is stopped, including a started stdio process, and the
  server is skipped with an error naming the limit. The error text has no URL
  query, fragment or credentials and no environment or header value of 8
  characters or more. A server from the agent configuration keeps failing
  session setup on any other connection failure, with no time limit. Invalid
  client-supplied servers (duplicate names, bad `socket_path`, undeclared
  OAuth) fail the request instead.
- **Availability:** a completed login applies to sessions that connect their
  MCP servers afterwards (new, loaded, resumed, forked), without restarting the
  agent. Sessions that are already running keep their current connections. If a
  refresh token is rejected during a live session, that server's tool calls
  fail with `authorization required for MCP server <name>; log in with provider
  mcp:<name>` until a new session connects after login.

### Other MCP server options

- `tasks = true` declares the MCP tasks extension to the server (default
  `false`); long-running tasks are followed until they finish.
- `cache = false` turns off response caching of tool listings (default `true`).
- `socket_path = "/run/mcp.sock"` (HTTP, Unix only) connects over a Unix domain
  socket; `url` is still used for addressing and the `Host` header.

### Tool Selection with MCP

```toml
# Enable all tools from a server
tools = ["filesystem.*"]

# Enable specific tools from a server
tools = ["filesystem.read_file", "filesystem.write_file"]

# Mix with built-in tools
tools = ["read_tool", "filesystem.*", "shell"]
```

### Tools that change during a session

An MCP server can add, remove or redefine tools while a session runs (a
`tools/list_changed` notification), and the offered tools can change in other
ways, for example when a skill changes the `skill` tool's description. Editing
the tool list at the head of a request invalidates the provider's prompt cache
for the whole conversation, so the agent avoids that where the provider allows
it:

- A provider that can change tools inside the conversation declares
  `tool_updates` in its chat capabilities. Today that is Anthropic, for the
  models that accept it: Opus 4.8, 5, 5.5 and 5.6; Sonnet 5.5 and 5.6; Haiku 5.5;
  and the Fable 5 and Mythos 5 families. Sonnet 5, Haiku 4.5 and older models do not.
  A provider plugin built before the declaration existed is treated as not
  declaring it.
- For such a provider the agent stores the offered tools in the session history
  as a baseline before the first request, after a compaction and after a model
  change. The baseline is the request's tool list and is never sent as a
  message. When the tools offered now differ from the baseline plus the changes
  stored after it, the agent stores one change (the definitions added or
  redefined, and the names removed) after the tool results and sends it as a
  message in the conversation. The tool list at the head of the request stays
  the same, so the cached prefix is still read and the request records
  `prefix_change = "none"`.
- Every other provider gets the tools offered now as the request's tool list, as
  before, and nothing is stored. A change then costs one cache rewrite and the
  request records `prefix_change = "tools"`. Baselines and changes stored under
  an earlier model stay in the history and are left out of requests to such a
  provider.

Tools are always sent ordered by name, so a restart or an MCP refresh that
reports the same tools does not change the request. Tool changes follow the
tool results of the step they were found in and are never placed between a tool
call and its result.

## Middleware Configuration

Middleware extends agent behavior through a pluggable stack. Building an agent (root agent or delegate) fails when an entry has an unknown `type` or invalid configuration; an entry turned off by its own config (for example `enabled = false`) is skipped. The initial session mode is the `mode` key on `[agent]` and `[[delegates]]`, not a middleware setting:

```toml
# Agent mode middleware (build/plan/review modes)
[[middleware]]
type = "agent_mode"
reminder = """<system-reminder>
You are in plan mode. Read-only access.
</system-reminder>"""
review_reminder = """<system-reminder>
You are in review mode. Provide feedback only.
</system-reminder>"""

# Limits middleware
[[middleware]]
type = "limits"
max_steps = 200
max_turns = 50

# Context middleware (token management)
[[middleware]]
type = "context"
warn_at_percent = 80
compact_at_percent = 90
fallback_max_tokens = 128000

# Deduplication check
[[middleware]]
type = "dedup_check"
threshold = 0.85
min_lines = 10

# Parallel edit guard (on in "warn" mode by default; "deny" rejects redundant same-file edits)
[[middleware]]
type = "parallel_edit_guard"
mode = "deny"

# Custom middleware (if registered)
[[middleware]]
type = "custom_middleware"
option1 = "value1"
option2 = 42
```

## Mesh Configuration

Enable cross-machine collaboration:

```toml
[mesh]
enabled = true
listen = "/ip4/0.0.0.0/tcp/9000"  # Multiaddr to listen on
discovery = "mdns"                 # "mdns" | "kademlia" | "none"
auto_fallback = false              # Allow mesh provider discovery

# Explicit peers to connect to
[[mesh.peers]]
name = "dev-gpu"
addr = "/ip4/192.168.1.100/tcp/9000"

# Request timeout for non-streaming calls, and how long a request may wait for
# the node serving a model to load it (the smaller value of the two nodes applies)
request_timeout_secs = 300
```

## Remote Agents

Define agents running on remote mesh nodes:

```toml
[[remote_agents]]
id = "gpu-coder"
name = "GPU Coder"
description = "Coder running on GPU server with fast model"
peer = "dev-gpu"           # References [[mesh.peers]] name
capabilities = ["gpu", "fast-model"]
```

## Sessions Database

Agent and profile TOML configs do not select database paths. A process uses one shared SQLite sessions database for the root agent and all profiles.

Database path precedence:

1. `qmtcode --db <path>`
2. `QMT_SESSIONS_DB` when set to a non-empty value
3. Default `<QMT_CONFIG_DIR or QMT_HOME or ~/.qmt>/sessions.db`

Programmatic builders may still call `.db(...)` as an explicit runtime override.

### Run leases

While a local session run is in progress, the process holds an exclusive OS file lock (a *run lease*) on
`<db-dir>/<db-stem>.run-leases/<session-id>.lock`, e.g. `~/.qmt/sessions.run-leases/`. The directory sits next to the
sessions database, so a separate `--db` gets separate leases.

- The operating system releases the lease when the process exits, including a crash or kill. This works the same on
  Linux, macOS and Windows.
- If a process dies mid-run, the session journal keeps a `run_started` without a `run_completed`. The next process that
  loads, cancels or stops that session sees the free lease and records `run_completed` with outcome `interrupted`, so the
  session no longer shows as running.
- A prompt sent to a session whose lease is held by another process fails with `session is running in another process`.
  A lease held only for a moment (while another process reconciles or deletes the session) delays the prompt briefly
  instead. Queued prompts of one process keep the lease between turns.
- Processes that take no lease (QueryMT versions before run leases, or a run that could not take one) are not
  visible to others: loading such a session elsewhere marks its live run `interrupted`. Restart running instances when
  upgrading.
- The lock files are empty and are kept after a run. Deleting a session removes its file when it is free.
- Leases are per machine. They are not reliable on network filesystems (NFS/SMB); keep the sessions database on a local
  disk. If the lease cannot be taken for any other I/O reason, the run proceeds without one.
- Sessions hosted on a remote node are not reconciled locally; the host closes its own runs.

## Migrating from `[quorum]`

`[quorum]` and `[planner]` are deprecated. A file written that way still loads and builds the same runtime (the planner is the root agent and the delegates are roster members), but every load logs a notice naming the replacement. A file that contains `[agent]` together with `[quorum]` or `[planner]` fails loading.

Old form:

```toml
[quorum]
cwd = "."
verification = true
snapshot_policy = "diff"
delegation_wait_policy = "any"
delegation_wait_timeout_secs = 600
max_parallel_delegations = 5

[planner]
provider = "anthropic"
model = "claude-sonnet-4-5-20250929"
tools = ["delegate", "read_tool", "shell"]

[[delegates]]
id = "coder"
provider = "anthropic"
model = "claude-sonnet-4-5-20250929"
tools = ["edit", "write_file", "shell", "read_tool"]
```

New form:

```toml
[agent]
cwd = "."
provider = "anthropic"
model = "claude-sonnet-4-5-20250929"
tools = ["delegate", "read_tool", "shell"]

[agent.delegation]
verification = true
wait_policy = "any"
wait_timeout_secs = 600
max_parallel = 5

[agent.execution.snapshot]
backend = "git"

[[delegates]]
id = "coder"
provider = "anthropic"
model = "claude-sonnet-4-5-20250929"
tools = ["edit", "write_file", "shell", "read_tool"]

[delegates.execution.snapshot]
backend = "git"
```

| `[quorum]` form | `[agent]` form |
|---|---|
| `[planner]` and `[planner.*]` | `[agent]` and `[agent.*]` |
| `[[planner.middleware]]` | `[[middleware]]` |
| `[quorum] cwd`, `[quorum.workspace]`, `[quorum.repository_knowledge]` | `[agent] cwd`, `[agent.workspace]`, `[agent.repository_knowledge]` |
| `delegation_wait_policy`, `delegation_wait_timeout_secs` (default `600`), `delegation_cancel_grace_secs`, `max_parallel_delegations` (per parent session), `verification` | `[agent.delegation]` `wait_policy`, `wait_timeout_secs`, `cancel_grace_secs`, `max_parallel` (per parent session), `verification` |
| `[quorum.delegation_summary]` | `[agent.delegation.summary]` |
| `delegation = false` | leave `delegate` out of `[agent] tools` |
| `snapshot_policy = "diff"` | `[agent.execution.snapshot] backend = "git"` on the agent and on each delegate (the undo/redo backend); `[agent] snapshot_policy = "diff"` is the default |
| `snapshot_policy = "metadata"`, or `"none"` or absent | `[agent] snapshot_policy = "metadata"` or `"none"`. Absent means `diff` under `[agent]`, so a `[quorum]` file without the key needs `snapshot_policy = "none"` to keep its behavior |
| `[[delegates]]`, `[[mcp]]`, `[mesh]`, `[[remote_agents]]`, `[dotagents]` | unchanged |

Delegates inherit the root's snapshot policy, as quorum delegates inherit the quorum's. The shipped `coder_agent`, `coder_delegate`, `learning_pair` and `multi_agent` profiles are written in the new form.

A `[[delegates]]` entry may also set `isolation = "inherit" | "isolated" | "shared"` (default `inherit`) and `peer = "<mesh peer>"` (routes the delegate's LLM calls to that node). `isolated` needs `[agent.workspace] enabled = true`. A remote agent that runs on another node is a `[[remote_agents]]` entry; see [Remote Agents](#remote-agents).

## Environment Variable Interpolation

Configuration supports environment variable interpolation:

```toml
[agent]
api_key = "${ANTHROPIC_API_KEY}"           # Required, error if missing
fallback_key = "${FALLBACK_KEY:-default}"  # Optional with default
```

Supported syntax:
- `${VAR}` - Required variable
- `${VAR:-default}` - Optional with default value

## Configuration Validation

The configuration system validates:
- Unique MCP server names
- Valid tool names (built-in or from MCP servers)
- Mesh peer references
- System prompt template syntax, and `vars.<name>` references against `[agent.vars]`
- `[agent.vars]` names, sources and `timeout_sec`
- Required fields (provider, model)

## Example Configurations

See the `examples/confs/` directory for complete examples:
- `single_coder.toml` - Single coder agent
- `coder_agent.toml` - Coder agent with full features
- `multi_agent.toml` - Agent with delegates
- `coder_delegate.toml`, `learning_pair.toml` - Agent with delegates, a delegation summary and workspace notes
- `coder_team.toml` - Orchestrator with an isolated coder, a reviewer that takes over the coder's worktree (`handoff_from`), a read-only arbiter and a read-only explorer

## Profiles Configuration

Profiles allow you to save and switch between different agent configurations.

### Profile Metadata

Add optional profile metadata to any configuration:

```toml
[profile]
id = "coder"
name = "Full-Featured Coder"
description = "Complete coding agent with all tools enabled"
tags = ["coding", "development", "full-access"]

[agent]
provider = "anthropic"
model = "claude-sonnet-4-5-20250929"
# ... rest of agent configuration
```

### Profile Storage

Profiles can be stored in:

1. **User profiles** (global): `~/.qmt/profiles/`
2. **Project profiles** (team-shared): `.qmt/profiles/`
3. **Embedded profiles**: Built-in with QueryMT

### Using Profiles

```bash
# List available profiles
cargo run --example qmtcode --list-profiles

# Use specific profile
cargo run --example qmtcode --profile coder

# Use custom profiles directory
cargo run --example qmtcode --profiles-dir ./my-profiles --profile custom
```

### Profile Configuration Examples

**Minimal profile:**
```toml
[agent]
provider = "anthropic"
model = "claude-sonnet-4-5-20250929"
tools = ["read_tool", "edit", "write_file"]
```

**Full profile with metadata:**
```toml
[profile]
id = "reviewer"
name = "Code Reviewer"
description = "Read-only code review specialist"
tags = ["review", "read-only"]

[agent]
provider = "anthropic"
model = "claude-sonnet-4-5-20250929"
mode = "review"
tools = ["read_tool", "glob", "search_text", "question"]
system = "You are a code review specialist."

[[middleware]]
type = "agent_mode"
```

For complete profiles documentation, see [Profiles Guide](profiles.md).

## Slash Commands Configuration

Slash commands extend the CLI with custom functionality.

### Command Locations

1. **User commands** (global): `~/.qmt/commands/`
2. **Project commands** (team-shared): `.qmt/commands/`

### Command File Format

Commands are markdown files with optional YAML frontmatter:

```markdown
---
description: "Analyze and optimize code"
argument-hint: "<file-path>"
model: "claude-sonnet-4-5-20250929"
allowed-tools: ["read_tool", "glob", "search_text"]
---

Please analyze and optimize the code in $1.

Focus on performance, memory efficiency, and readability.
```

### Built-in Commands

QueryMT includes several built-in commands:

- `/help [command]` - Show help information
- `/mcp <subcommand>` - Manage MCP servers
- `/clear` - Clear screen
- `/exit` - Exit application

### Using Slash Commands

```bash
# Type / to see available commands
> /optimize src/main.rs

# Tab completion
> /opt<TAB>  # Completes to /optimize

# Arguments
> /review HEAD --focus security
```

For complete slash commands documentation, see [Slash Commands Guide](slash-commands.md).

## Shell Tool

The built-in `shell` tool runs a command and returns `exit_code`, `stdout` and `stderr`.

- **Timeout.** The optional `timeout_secs` argument (an integer of at least 1, default 1800) bounds one command. When it
  expires the command and the processes it started are killed, and the call returns an ordinary result with the
  output so far, `"timed_out": true` and a `note`. A hung command therefore ends by itself instead of holding a turn.
- **Progress.** While a command runs, the tool reports `running 4m10s, 18 KB of output` every 10 seconds, whether or not
  the command prints anything. These events are transient: clients show them, they are not stored and never reach the
  model. They also keep the [delegation watchdog](delegation.md#stalled-delegates) from mistaking a long quiet command
  (a build, a test run) for a stalled delegate.
- **Long output.** Output over `[agent.execution.tool_output]` `max_lines` or `max_bytes` keeps its **end**, not its
  start: the model gets the exit status and the last lines of stdout and stderr, each led by a line saying how much
  came before it. The two streams share the limits, and a short one leaves its share to the other. The complete output
  is saved as plain text, one real line per output line, to the overflow file named in the notice, so `search_text`
  and `read_tool` work on it. With `overflow_storage = "discard"` nothing is saved.

Other tools keep the first lines of an over-long result.

## Tool Argument Handling

Builtin tool parameters use `snake_case` names everywhere. The edit tools were the
only exception and were renamed in a single release:

| Tool | Canonical parameters |
|---|---|
| `edit` | `file_path`, `old_string`, `new_string`, `replace_all` |
| `multiedit` | `file_path`, `edits[]` of `old_string`, `new_string`, `replace_all` |
| `replace_symbol` | `replacements[]` of `path`, `symbol`, `kind`, `occurrence`, `expected_hash`, `new_text`; `root` |

**Permanent aliases.** The previous camelCase names (`filePath`, `oldString`,
`newString`, `replaceAll`, `newText`, `expectedHash`) and the short forms `old_str` /
`new_str` are still accepted, at the top level and inside `edits` / `replacements`
items, and are renamed to the canonical names before the call is processed. Aliases
are never advertised to the model and exist only for builtin tools: MCP and provider
tools receive their keys unchanged. Sending two spellings of one parameter (for
example `new_string` and `newString`) is rejected, even when the values are equal.

**Closed schemas.** Every builtin object schema sets `additionalProperties: false`, so
an unknown key fails validation instead of being ignored.

**Unambiguous shape repairs.** Before validation the schema is used to repair
mistakes that have one reading: a JSON string where an array or object is expected, an
integer sent as a string (`"466, "`), a single string where an array of strings is
expected, and a single edit or replacement sent without its `edits` / `replacements`
array. Broken JSON, string-typed content (such as edit text that happens to contain
JSON) and union-typed values are never modified.

`search_text` and `glob` refuse a `path` that is the filesystem root (`/`), unless
it is the working directory: such a search walks the whole disk.

`search_text.exclude` accepts either one glob string or an array of globs. A
`question` header longer than 12 characters is accepted and shortened to its first 12
Unicode scalar values before it is shown.

### Raw and effective arguments

Every tool call has two argument representations with separate owners:

| Representation | What it is | Consumed by |
|---|---|---|
| **Raw** | The argument text exactly as the model emitted it (aliases, stringified containers, odd whitespace). Never rewritten. | Stored assistant output/history, provider replay on the next request, diagnostics. |
| **Effective** | Normalised, hook-adjusted and validated arguments of the prepared call. | `pre_tool_use` hooks (the normalised input), validation, file-access scheduling, middleware review (`ParallelEditGuard`), permission checks, tool invocation, snapshots, `ToolCallStart` events, progress records, `post_tool_use` hooks, and the `tool_arguments` stored on tool results. |

A repair therefore never rewrites history: the assistant message keeps what the model
sent, while the matching tool result records what actually ran, including a target
changed by a hook.

### Preparation order

Each call is prepared once, in model order, and the prepared call (not the raw
text) is what gets scheduled and executed:

0. Reject invalid outer input (see [Invalid outer input](#invalid-outer-input)). No
   hook, permission check or tool sees such a call.
1. Normalise the raw arguments (aliases, shape repairs). Conflicting spellings reject
   the call before any hook runs.
2. Run `pre_tool_use` hooks once on the normalised input. A hook `updated_input` is
   normalised the same way; a hook block wins over a conflict inside its replacement.
3. Validate the effective arguments against the tool schema.
4. Declare the call's file access from the effective arguments.
5. Middleware reviews the prepared batch (`on_prepared_tool_calls`) and may reject
   calls, for example `ParallelEditGuard` in `deny` mode.
6. Conflict-aware waves are planned from the declared accesses and executed.

Preparation happens one execution segment at a time. A segment is a run of
parallel-safe calls, or a single stateful/clarification barrier call. Calls after a
barrier are prepared only after it finished, so their hooks see its effects (for
example an updated task state). Calls skipped by cancellation or by a clarification
answer are never prepared: their hooks do not run and they receive a synthetic result
in model order. Every call ends with exactly one result.

### Invalid outer input

For every provider, a call whose raw arguments are malformed JSON, are not a JSON
object, or were marked invalid by the provider is **never executed**. It is rejected
before hooks, permission checks and invocation, and receives exactly one error result
whose text is `{"INVALID_JSON": "<raw input>"}`. The raw input is cut to 2,000 Unicode
scalar values. Invalid input never becomes an executable `{}`.

The Anthropic provider marks a streamed tool call invalid when its completed buffer is
not a JSON object, and when `max_tokens` interrupts the block, even if the partial
buffer happens to parse. Each interrupted block completes exactly once, before the
response terminates. A block that finished normally before the limit is not
invalidated, and a block with no input deltas is the valid zero-argument call `{}`. The
marker travels on the canonical function-call item and is carried onto the prepared
call; it is not inferred from the argument text.

This is different from an unrepaired value *inside* a valid object:

```jsonc
// Invalid outer input: rejected as INVALID_JSON, hooks and tool never run.
{"edits": [

// Valid outer object, unrepairable nested string: reaches schema validation, so hooks
// run once and the error lists the violation with a hint.
// /edits: expected array, got string: "[{\"old_string\": ..."; hint: `edits` must be
// a JSON array of objects, not a string containing JSON
{"file_path": "a.rs", "edits": "[{\"old_string\": \"x\", "}
```

The rejected call keeps its raw arguments in stored assistant history, and the tool
result records them as emitted (there are no effective arguments to record).

### Anthropic history replay

Anthropic requires `tool_use.input` to be an object. When an assistant tool call whose
stored arguments are not a JSON object is replayed, the provider sends `input: {}` and
logs a warning containing the call ID (never the argument text). That `{}` is a protocol
placeholder only: stored history keeps the raw arguments, the matching error result
stays in place, and the placeholder is never executed.

## New Tools Reference

QueryMT includes several new code intelligence tools:

### Code Structure Tools

#### `index`

Produce a compact structural skeleton of source files:

```bash
# Example tool call
index(path="src/main.rs")
```

**Returns:**
- Imports, types, classes, traits, impls, functions, tests
- Line ranges for each item
- Supports Rust, Python, TypeScript, JavaScript, Go, Java, C, C++

#### `get_symbol`

Read structured AST symbols from source files:

```bash
# Example tool call
get_symbol(requests=[{path: "src/lib.rs", symbol: "MyStruct", kind: "struct"}])
```

**Parameters:**
- `path`: File path
- `symbol`: Symbol name or qualified name
- `kind`: Symbol kind filter (function, method, class, struct, enum, trait, impl, type, const, module, test, any)
- `occurrence`: 0-based occurrence when multiple symbols match
- `context_lines`: Number of surrounding lines to include

#### `get_function`

Read one or more functions from source files by name:

```bash
# Example tool call
get_function(paths=["src/lib.rs"], names=["my_function", "helper"])
```

**Returns:**
- Line-numbered function bodies
- Digest metadata
- Context lines (configurable)

#### `replace_symbol`

Replace entire symbol bodies using AST byte ranges:

```bash
# Example tool call
replace_symbol(replacements=[{
    path: "src/lib.rs",
    symbol: "my_function",
    new_text: "fn my_function() -> i32 { 42 }"
}])
```

**Features:**
- AST-aware replacement
- Resolves all replacements before writing
- Rejects overlapping replacements
- Rejects stale writes (hash mismatch)

#### `find_symbol_references`

Find references to symbols across the codebase:

```bash
# Example tool call
find_symbol_references(paths=["src/lib.rs"], symbols=["MyStruct"])
```

**Returns:**
- All references to the symbol
- File paths and line numbers
- Reference context

### Tool Configuration

Tools are configured in the `[agent]` section:

```toml
[agent]
tools = [
    # File operations
    "edit", "read_tool", "write_file", "multiedit", "replace_symbol",
    
    # Search & navigation
    "glob", "search_text", "ls",
    
    # Execution
    "shell",
    
    # Task management
    "create_task", "todowrite", "todoread",
    
    # User interaction
    "question",
    
    # Web browsing
    "browse",
    
    # Code intelligence
    "index", "get_symbol", "get_function", "replace_symbol", "find_symbol_references"
]
```

### Tool approval

```toml
[agent.permissions]
ask         = ["shell"]              # prompt; "Allow for this session" is offered
always_ask  = ["ibkr.place_order"]   # prompt on every call, never remembered
timeout_sec = 120                    # unanswered prompts are rejected; unset waits
```

The same `[permissions]` table is accepted under `[agent]` and each `[[delegates]]`. Entries are tool selectors: `shell` (built-in or provider tool), `server.tool` (one MCP tool) or `server.*` (every tool of an MCP server). A bare name never matches an MCP tool. Loading fails when an MCP selector names a server that is not configured, or when `tools` is set and does not select a listed tool.

Approval works the same for built-in, MCP and provider tools, and runs before the tool does:

| Situation | Prompt options |
| --- | --- |
| Tool matched by `ask` | Allow once, Allow for this session, Reject |
| Tool matched by `always_ask` (wins over `ask`) | Allow once, Reject |
| `pre_tool_use` hook returns `ask` | Allow once, Reject; the hook's reason is the prompt title |
| `pre_tool_use` hook returns `allow` | No prompt, even for a listed tool |
| Tool that asks by default (`accept_delegation_result`), no configuration | Allow once, Allow for this session, Reject; listing it in `always_ask` asks on every call; a `pre_tool_use` `allow` hook skips it |

"Allow for this session" covers later calls of the same server-qualified tool in that session only. It never applies to `always_ask` tools, hook asks or other sessions, and a rejection is never remembered. A denied call returns an error to the model that names the reason (rejected, timed out, run cancelled, task not active, or the `permission_request` hook's message) and says the tool was not run. A call whose task is not active is denied without a prompt.

`timeout_sec` applies to every prompt, including hook asks when both lists are empty. Unattended profiles (schedules, headless runs) must set it, or add `permission_request` hooks, otherwise they wait at the first prompt. A prompt that is not answered, or whose client is not attached, is never granted automatically. See [Session Interactions](mesh.md#session-interactions) for the full lifecycle and the all-nodes-upgrade requirement (`RemoteNodeUpgradeRequired`).

Snapshots need no per-tool list. A call is snapshotted when a snapshot policy other than `none` is enabled (`[agent]` and `AgentBuilder` default to `diff`; set `[agent] snapshot_policy` to change it), the session has a working directory, and the tool does not declare itself read-only. Read-only tools are the built-ins that only read or only change session and knowledge state (for example `read_tool`, `search_text`, `delegate`, `todowrite`, `skill`) and MCP tools with `readOnlyHint = true`. Every other built-in (`edit`, `shell`, `accept_delegation_result`, ...) and every MCP tool without the hint is treated as mutating. Calls that reach no registered tool (the LLM-client provider fallback) are not snapshotted. With the `diff` policy each session reuses its last workspace tree, so a call only re-hashes files whose size or modification time changed. A delegate running in its own worktree is snapshotted in that checkout, not in the root agent's.

The removed keys `assume_mutating`, `mutating_tools`, `confirm_tools` and `confirm_timeout_sec` are rejected as unknown fields; see the CHANGELOG for replacements.

## Scheduled Tasks Configuration

QueryMT supports scheduled tasks for autonomous recurring work. Schedules are created at runtime with the `querymt/schedules/create` ACP extension, not through static TOML configuration. The embedded dashboard discovers schedule capabilities through ACP.

### Schedule Types

#### Interval Schedules

Run tasks at fixed intervals. Trigger JSON format:

```json
{ "type": "interval", "seconds": 3600 }
```

#### Event-Driven Schedules

Run tasks when accumulated events meet a threshold. Trigger JSON format:

```json
{
  "type": "event_driven",
  "event_filter": {
    "event_kinds": ["knowledge_ingested"],
    "threshold": 10,
    "session_public_id": null
  },
  "debounce_seconds": 120
}
```

#### One-Time Schedules

Fire exactly once at a specified time. Trigger JSON format:

```json
{ "type": "once_at", "at": "2026-06-01T09:00:00Z" }
```

### Creating Schedules

Create schedules with the `querymt/schedules/create` ACP extension:

```json
{
  "session_id": "<session-public-id>",
  "prompt": "Check for updates and summarize changes",
  "trigger": { "type": "interval", "seconds": 3600 },
  "max_steps": 50,
  "max_cost_usd": 0.10,
  "max_runs": null
}
```

### Example Configurations for Scheduled Agents

See `examples/confs/watchdog.toml`, `examples/confs/standup_bot.toml`, and `examples/confs/research_journal.toml` for agent configurations designed for scheduled use. These agents are configured with appropriate execution limits for autonomous scheduled cycles.

## VS Code / Language Intelligence

QueryMT can provide language intelligence (LSP-like features) when connected to a VS Code client. This is not configured via TOML; instead, the VS Code extension connects to QueryMT via ACP and provides workspace query support for tools like `language_query`.

The `language_query` tool is available in the built-in tools list and can query the connected editor for:
- Hover information
- Go-to-definition
- Find references
- Completions

This requires a VS Code extension that implements the workspace query bridge.

## Migration Notes

### From Old Config Format

If you have old configurations, note these changes:
- `system` now supports file references and arrays
- `execution` section is nested under agent/delegate
- Middleware uses `type` field instead of direct fields
- Mesh configuration moved to top-level `[mesh]` section
- Profiles added with `[profile]` section
- Slash commands stored in `.qmt/commands/`
- New tools: `index`, `get_symbol`, `get_function`, `replace_symbol`, `find_symbol_references`
- Scheduled tasks created via ACP extensions, not TOML config

### New Features Since Last Documentation Update

1. **Profiles**: Save and switch between configurations
2. **Slash Commands**: Custom commands via markdown files
3. **Internet Mesh**: iroh transport with invite tokens
4. **Remote Sessions**: Forking, resuming, recovery
5. **Code Intelligence Tools**: AST-aware code analysis
6. **Scheduled Tasks**: Autonomous recurring work via ACP extensions
7. **Language Intelligence**: VS Code integration via `language_query` tool
8. **Streaming Stability**: Robust stream handling with reconnection
9. **Multi-Transport**: LAN + Internet mesh simultaneously

## Related Documentation

- [Overview](index.md) - Architecture and concepts
- [Mesh Networking](mesh.md) - Cross-machine collaboration
- [Profiles](profiles.md) - Configuration profiles
- [Slash Commands](slash-commands.md) - Custom commands
- [Delegation](delegation.md) - Multi-agent configuration
- [Middleware](middleware.md) - Processing pipeline
- [Examples](examples.md) - Configuration examples
- [API Reference](api_reference.md) - Rust API documentation
