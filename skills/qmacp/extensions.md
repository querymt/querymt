# Extensions

A manifest is a TOML file that adds commands for an ACP extension at runtime, and can carry
the extension's client advertisement, scripted replies and a discovery method. No qmacp
release is needed. The embedded `querymt` manifest covers the `_querymt/*` methods that have
no typed command. Its commands take typed arguments taken from the server's request structs
(a session id or workspace id is positional, optional fields are `--flags`, booleans are
switches); `ext describe querymt NAME` lists them. Only three commands take the whole request
as one required `json` argument (inline, `@PATH` or `-`), because their payload is a nested or
null-able object: `agents add`, `session set-delegate-model`, `schedules create`. Global flags
come before `ext`.

```sh
qmacp ext list --offline
qmacp ext describe querymt worktree merge
qmacp --quiet ext querymt worktree list
qmacp --quiet ext querymt worktree status WORKSPACE_ID
qmacp --quiet ext querymt worktree merge --session-id S1 --commit abc --archive
qmacp --quiet ext querymt session history S1 BEFORE_TOKEN --max-turns 5
qmacp --quiet ext querymt schedules create @schedule.json
qmacp --quiet --ext ./acme.toml ext acme sync --force
qmacp --quiet --ext ./acme.toml ext --force acme sync
qmacp --quiet --ext ./acme.toml --use-ext acme prompt --new hi
qmacp --quiet ext list
```

## Where manifests come from

Load order (a later source replaces a namespace of an earlier one entirely, with a stderr
note naming both files unless `--quiet`): the embedded `querymt` manifest;
`<config dir>/ext/*.toml` (name order); the config file's `ext` paths (relative to the file);
each `QMACP_EXT_PATH` entry; each `--ext PATH` (a file or a directory of `*.toml`).
The working directory is never searched. `--no-ext` skips everything except the embedded
manifest and `--ext`.

Only `--ext` is strict: a missing or invalid file exits 1 naming the file and key before
connecting. Any other invalid manifest is skipped with a stderr note and listed under
`skipped` by `ext list`; an unknown namespace is a usage error that names skipped files.

## Running a command

`qmacp ext [--force] NAMESPACE NAME… [ARGS]` sends the command's request (or notification)
after `initialize`, applying `--meta`, and prints the result verbatim (after `unwrap`).
A notification prints the `notify` receipt. `ext` lines work in `exec`. Use
`ext NAMESPACE --help` for the commands and arguments of a namespace.

- Arguments: `--NAME VALUE` with `_` spelled `-`; a non-positional boolean is a switch
  (`--flag`, `--flag=false`); positionals are taken in declaration order; a `json`
  argument takes inline JSON, `@PATH` or `-` (stdin, at most one).
- A value that does not parse as its type exits 1 and sends nothing.
- A `requires` gate that fails exits 3 with `kind: "unsupported"`, nothing sent;
  `--force` skips it.
- `unwrap` that finds nothing exits 3 with the whole result in `recovery`.

## Manifest reference

Every table rejects unknown keys. Errors name the file and the key.

| Key | Type | Default | Limits |
|---|---|---|---|
| `version` | integer | required | must be 1 |
| `namespace` | string | required | 1-64 chars `[a-z0-9][a-z0-9.-]*`; not `list`, `describe`, `help` |
| `description` | string | `""` | |
| `[advertise]` | table | empty | keys set `clientCapabilities._meta` at `initialize` |
| `[[reply]]` | tables | none | `method` (exact or trailing `*`) plus exactly one of `result` (any), `error` (`{code, message, data?}`) or `exec` (program) |
| `[discovery]` | table | none | `method` (called with `{}`), `methods` (JSON pointer to an array of names), optional `notifications` (pointer) |
| `[[command]]` | tables | at least one | |
| `command.name` | string | required | words `[a-z][a-z0-9-]*`, unique in the namespace; a name must not be the start of another |
| `command.method` | string | required | non-empty; sent verbatim |
| `command.kind` | string | `"request"` | `"request"` or `"notification"` |
| `command.about` | string | `""` | |
| `command.timeout_secs` | integer | the request timeout | 1-86400; not on a notification |
| `command.unwrap` | string | none | JSON pointer applied to the result; not on a notification |
| `command.params` | any | `{}` | template; a string that is exactly `"{NAME}"` is replaced by that argument's value; no other interpolation |
| `command.requires` | table | none | `initialize` (pointer, value present and not false/null), or `method` + `pointer` + `contains` |
| `[[command.arg]]` `name` | string | required | `[a-z_][a-z0-9_]*`, unique, not `help` |
| `type` | string | `"string"` | `string`, `integer`, `number`, `boolean`, `json` |
| `positional` | boolean | false | a required positional must not follow an optional one |
| `required` | boolean | false | |
| `default` | value | none | must match `type` |
| `help` | string | `""` | |

Placeholders for undeclared arguments are manifest errors. An absent argument without a
default drops its object entry or array element, and a template that is one absent
placeholder becomes `{}`; an explicit `null` for a `json` argument is sent.

## Advertisement and replies

`[advertise]` and `[[reply]]` apply only while the namespace is active: the command is
`ext NAMESPACE …`, `--use-ext NAMESPACE` names it, or a line of an `exec` batch uses it.
An `--advertise` flag with the same key and a command-line `--reply*` for the same method
win. `--use-ext` with an unknown namespace exits 1. ACP lets a client or agent advertise an
extension by a reverse-DNS key in the `_meta` of a capabilities object at `initialize`;
it defines no method discovery, which is why `[discovery]` exists.

## Discovery

`ext list` prints `commands`, `advertised` (every `_meta` key in the initialize result, with
its JSON pointer and value), `discovered` (one entry per namespace that declares
`[discovery]`: `null` when the agent answers `-32601`, `{"error":…}` for another error, else
its methods with `covered` true when a loaded command's `method` matches after removing one
leading `_`) and `skipped`. `ext list --offline` prints `commands` and `skipped` only.

## Example: a non-QueryMT extension

```toml
version = 1
namespace = "acme"
description = "Acme workspace extension"

[advertise]
"com.acme/workspace" = true

[[reply]]
method = "_acme/workspace/query"
result = { buffers = [] }

[discovery]
method = "_acme/capabilities"
methods = "/methods"

[[command]]
name = "buffers list"
method = "_acme/workspace/buffers"
about = "List open buffers"
timeout_secs = 20
unwrap = "/buffers"
params = { language = "{language}", limit = "{limit}" }
[command.requires]
initialize = "/agentCapabilities/_meta/com.acme~1workspace"
[[command.arg]]
name = "language"
help = "Filter by language"
[[command.arg]]
name = "limit"
type = "integer"
default = 50

[[command]]
name = "file opened"
method = "_acme/file_opened"
kind = "notification"
params = { path = "{path}" }
[[command.arg]]
name = "path"
positional = true
required = true
```

```sh
qmacp --quiet --ext ./acme.toml ext acme buffers list --language rust
qmacp --quiet --ext ./acme.toml ext acme file opened /src/main.rs
qmacp --ext ./acme.toml ext describe acme buffers list
```
