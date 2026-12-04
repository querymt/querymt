# qmacp-extension-manifests Specification

## Purpose

Lets users add commands for ACP extensions at runtime through declarative manifest files, carry an extension's advertisements and replies in the same file, discover the extensions an agent offers, and use QueryMT's extension methods without qmacp releasing a new typed command for each.

## Requirements

### Requirement: Manifests are loaded only from explicit locations

qmacp SHALL load `*.toml` manifests in this order: the embedded `querymt` manifest; `<qmacp config dir>/ext/`; the config file's `ext` paths; each `QMACP_EXT_PATH` entry (path-list separated); each `--ext PATH` (file or directory). Files in a directory SHALL load in name order. qmacp SHALL NOT load manifests from the working directory unless it is named explicitly. `--no-ext` SHALL skip every source except the embedded manifest and `--ext`.

#### Scenario: Working directory manifests are ignored
- **WHEN** the current directory contains `ext/evil.toml` and no option or variable names it
- **THEN** `qmacp ext list --offline` does not include its commands

#### Scenario: Explicit manifest is loaded
- **WHEN** a user runs `qmacp --ext ./ws.toml ext list --offline`
- **THEN** the commands declared in `ws.toml` are listed

#### Scenario: No-ext skips installed manifests
- **WHEN** `<qmacp config dir>/ext/acme.toml` exists and a user runs `qmacp --no-ext ext list --offline`
- **THEN** no `acme` command is listed and the embedded `querymt` commands are

### Requirement: A later source replaces a namespace

When two loaded manifests declare the same namespace, the one loaded later SHALL replace the earlier one entirely, and qmacp SHALL write a stderr diagnostic naming both sources unless `--quiet`. The embedded `querymt` manifest SHALL be replaceable the same way.

#### Scenario: User querymt manifest overrides embedded commands
- **WHEN** `--ext` loads a manifest with `namespace = "querymt"` defining only `foo`
- **THEN** `qmacp ext list --offline` shows `querymt foo` and none of the embedded querymt commands

#### Scenario: Explicit manifest shadows an installed one
- **WHEN** `<qmacp config dir>/ext/acme.toml` and `--ext ./dev.toml` both declare `namespace = "acme"`
- **THEN** the `acme` commands come from `dev.toml` only, and stderr names both files

### Requirement: Only explicit manifests are strict

A manifest named by `--ext` that is missing, unreadable or invalid SHALL exit 1 naming the file and key, before connecting. An invalid manifest from any other source SHALL be skipped with a stderr diagnostic naming the file and key, so other commands keep working. `ext list` SHALL report skipped files under `skipped`. An unknown namespace SHALL be a usage error that names any skipped files.

#### Scenario: Missing explicit manifest path
- **WHEN** a user runs `qmacp --ext ./missing.toml caps`
- **THEN** qmacp exits 1 naming the missing path and does not connect

#### Scenario: Broken installed manifest does not break other commands
- **WHEN** `<qmacp config dir>/ext/bad.toml` has an unknown key and a user runs `qmacp caps`
- **THEN** `caps` exits 0 and stderr holds a diagnostic naming `bad.toml`

#### Scenario: Skipped manifest is listed
- **WHEN** the same file exists and a user runs `qmacp ext list --offline`
- **THEN** `skipped` holds an entry with that file's path and the reason

### Requirement: Manifest top-level keys

A manifest SHALL contain `version` (integer, required, must be `1`), `namespace` (string, required, 1–64 characters matching `[a-z0-9][a-z0-9.-]*`, not `list`, `describe` or `help`) and at least one `[[command]]`. It MAY contain `description` (string, default empty), `[advertise]`, `[[reply]]` and `[discovery]`. An unknown key, wrong type or invalid value SHALL be reported naming the file and key.

#### Scenario: Unsupported manifest version is rejected
- **WHEN** a manifest loaded with `--ext` declares `version = 2`
- **THEN** every qmacp command exits 1 with an error naming the file and `version`, before connecting

#### Scenario: Unknown manifest key is rejected
- **WHEN** a manifest loaded with `--ext` contains a top-level key `colour`
- **THEN** qmacp exits 1 naming the file and `colour`

#### Scenario: Reserved namespace is rejected
- **WHEN** a manifest loaded with `--ext` declares `namespace = "help"`
- **THEN** qmacp exits 1 naming the file and `namespace`

#### Scenario: Namespace starting with a hyphen is rejected
- **WHEN** a manifest loaded with `--ext` declares `namespace = "-x"`
- **THEN** qmacp exits 1 naming the file and `namespace`

### Requirement: Manifest command identity keys

Each `[[command]]` SHALL define:

- `command.name`: required string of space-separated words matching `[a-z][a-z0-9-]*`, unique within the namespace.
- `command.method`: required, non-empty wire method name, sent verbatim.
- `command.kind`: `"request"` (default) or `"notification"`.
- `command.about`: string, default empty.

An invalid or unknown key SHALL be reported naming the file and key.

#### Scenario: Duplicate command name in a namespace is rejected
- **WHEN** two commands in one namespace of a manifest loaded with `--ext` are both named `session pin`
- **THEN** qmacp exits 1 naming the file and `command.name`

### Requirement: Manifest command response keys

Each `[[command]]` MAY define:

- `command.timeout_secs`: integer seconds from 1 to 86400, default the request timeout in effect.
- `command.unwrap`: an RFC 6901 JSON pointer string applied to the result, default none.

Either key on a `notification` command, an out-of-range timeout, or a malformed pointer SHALL be reported naming the file and key.

#### Scenario: Unwrap on a notification command is rejected
- **WHEN** a command in a manifest loaded with `--ext` has `kind = "notification"` and declares `unwrap = "/data"`
- **THEN** qmacp exits 1 naming the file and `command.unwrap`

#### Scenario: Timeout out of range is rejected
- **WHEN** a command in a manifest loaded with `--ext` declares `timeout_secs = 0`
- **THEN** qmacp exits 1 naming the file and `command.timeout_secs`

### Requirement: Manifest command arguments

Each `[[command.arg]]` SHALL define:

- `name`: required, `[a-z_][a-z0-9_]*`, unique per command, not `help`.
- `type`: one of `string`, `integer`, `number`, `boolean` or `json`; default `string`.
- `positional`: boolean, default false.
- `required`: boolean, default false.
- `default`: a value of that type, default none.
- `help`: string, default empty.

A value that does not parse as its type SHALL be a usage error at invocation, with nothing sent.

#### Scenario: Typed argument is validated at invocation
- **WHEN** an argument `limit` has `type = "integer"` and a user passes `--limit ten`
- **THEN** qmacp exits 1 and sends no request

#### Scenario: Missing required argument
- **WHEN** a required positional argument is omitted
- **THEN** qmacp exits 1 with a usage message and sends no request

### Requirement: Manifest arguments have a fixed command-line spelling

A non-positional argument SHALL be given as `--NAME VALUE`, with underscores in NAME written as hyphens. A non-positional `boolean` SHALL be a switch: `--NAME` means true and `--NAME=false` means false. Positional arguments SHALL be taken in declaration order, and a required positional declared after an optional one SHALL be a manifest error. A `json` argument SHALL accept inline JSON, `@PATH`, or `-` for stdin (at most one per invocation).

#### Scenario: Underscore argument is spelled with a hyphen
- **WHEN** a command declares the argument `session_id` and a user passes `--session-id s1`
- **THEN** the argument's value is `s1`

#### Scenario: Boolean argument is a switch
- **WHEN** a command declares `pinned` with `type = "boolean"` and a user passes `--pinned`, and in a second run `--pinned=false`
- **THEN** the value is `true` in the first run and `false` in the second

#### Scenario: Json argument reads a file
- **WHEN** a command declares `spec` with `type = "json"`, `spec.json` holds `{"a":1}`, and a user passes `--spec @spec.json`
- **THEN** the argument's value is `{"a":1}`

#### Scenario: Required positional after an optional one is rejected
- **WHEN** a manifest loaded with `--ext` declares an optional positional followed by a required positional
- **THEN** qmacp exits 1 naming the file and the second argument

### Requirement: Params are built from a template

`command.params` (any TOML value, default `{}`) SHALL be the params template. A string exactly `"{NAME}"` for a declared argument SHALL be replaced by that argument's typed value, at any depth, including the template as a whole. No other interpolation SHALL happen. A placeholder for an undeclared argument SHALL be a manifest error.

#### Scenario: Template substitutes typed values
- **WHEN** the template is `{session_id = "{session_id}", pinned = true}` and a user runs `qmacp ext querymt session pin s1`
- **THEN** the server receives params `{"session_id":"s1","pinned":true}`

#### Scenario: Partial placeholders are not interpolated
- **WHEN** the template contains `"id-{session_id}"`
- **THEN** that string is sent literally as `id-{session_id}`

#### Scenario: Whole params come from one json argument
- **WHEN** the template is the string `"{spec}"`, `spec` has `type = "json"`, and a user passes `--spec '{"cron":"* * * * *"}'`
- **THEN** the server receives params `{"cron":"* * * * *"}`

### Requirement: Absent template arguments are omitted

When a placeholder's argument is absent and has no default, an object entry or array element holding that placeholder SHALL be omitted, and a template that is one placeholder SHALL become `{}`. A `json` argument given as `null` is present and SHALL send `null`.

#### Scenario: Absent optional argument is omitted
- **WHEN** the template is `{session_id = "{session_id}", limit = "{limit}"}` and `limit` is optional, has no default, and is not given
- **THEN** the params contain `session_id` only

#### Scenario: Absent argument is dropped from an array
- **WHEN** the template is `{ids = ["{first}", "{second}"]}` and only `first` is given as `a`
- **THEN** the server receives params `{"ids":["a"]}`

#### Scenario: Explicit null is sent
- **WHEN** the template is `{value = "{value}"}`, `value` has `type = "json"`, and a user passes `--value null`
- **THEN** the server receives params `{"value":null}`

### Requirement: Commands can be gated on advertised support

`command.requires` is optional. With `requires.initialize` (a JSON pointer), the value there in the initialize result SHALL be present and not false or null. With `requires.method`, `requires.pointer` and `requires.contains`, calling that method SHALL return an array at that pointer that contains that string. If the check fails, qmacp SHALL exit 3 with `kind: "unsupported"` without sending the command. `qmacp ext --force NAMESPACE NAME…` SHALL skip the check.

#### Scenario: Unadvertised extension is not called
- **WHEN** a command requires `contains = "querymt/session/setPinned"` in `/methods` of `_querymt/capabilities` and the server's list lacks it
- **THEN** qmacp exits 3 with `kind: "unsupported"` and never sends `_querymt/session/setPinned`

#### Scenario: Initialize-advertised extension passes the gate
- **WHEN** a command requires `initialize = "/agentCapabilities/_meta/com.example~1workspace"` and the agent advertises `true` there
- **THEN** the command's request is sent

#### Scenario: Force skips the gate
- **WHEN** the gate of `acme sync` would fail and a user runs `qmacp ext --force acme sync`
- **THEN** the command's request is sent without the gate's discovery request

### Requirement: Ext commands run and print like raw calls

`qmacp ext NAMESPACE NAME… [ARGS]` SHALL send the command's request or notification after `initialize`, applying global `--meta`. A request's result SHALL be printed verbatim, after the `unwrap` pointer if one is set. An `unwrap` pointer missing from the result SHALL exit 3 with the full result in `recovery`. A notification SHALL print the `notify` receipt. Ext commands SHALL be accepted in `exec`.

#### Scenario: Unwrap selects part of the result
- **WHEN** a command has `unwrap = "/data"` and the server answers `{"status":"ok","data":{"x":1}}`
- **THEN** stdout is `{"x":1}`

#### Scenario: Missing unwrap target is an RPC error
- **WHEN** a command has `unwrap = "/data"` and the server answers `{"status":"ok"}`
- **THEN** qmacp exits 3 and the error's `recovery` contains the full result

#### Scenario: Ext command inside exec
- **WHEN** an exec batch contains the line `ext querymt worktree list`
- **THEN** that line sends `_querymt/worktree/list` on the batch connection

### Requirement: A manifest can advertise client capabilities

`[advertise]` (table, default empty) SHALL map keys to values that qmacp sets in `clientCapabilities._meta` at `initialize`, like `--advertise`. It SHALL apply only when the command is `ext NAMESPACE …` for that manifest, when `--use-ext NAMESPACE` names it, or when a line of an `exec` batch uses that namespace. An `--advertise` flag with the same key SHALL win. `--use-ext` with an unknown namespace SHALL exit 1.

#### Scenario: Manifest advertisement is sent for its own command
- **WHEN** the `acme` manifest has `[advertise]` with `"com.acme/workspace" = true` and a user runs `qmacp ext acme sync`
- **THEN** the `initialize` request carries `clientCapabilities._meta["com.acme/workspace"] = true`

#### Scenario: Installed manifest does not change other commands
- **WHEN** the same manifest is loaded and a user runs `qmacp caps`
- **THEN** the `initialize` request carries no `com.acme/workspace` entry

#### Scenario: Use-ext applies a manifest to prompt
- **WHEN** a user runs `qmacp --use-ext acme prompt --new hi`
- **THEN** the `initialize` request carries the `com.acme/workspace` entry

### Requirement: A manifest can answer agent requests

Each `[[reply]]` SHALL have `reply.method` (string, required: an exact name or a prefix ending in `*`) and exactly one of `reply.result` (any value), `reply.error` (table with `code` integer, `message` string and optional `data`) or `reply.exec` (string program). They SHALL act as `--reply`, `--reply-error` and `--reply-exec` under the activation rule of `[advertise]`. A command-line responder that matches the same request SHALL win.

#### Scenario: Manifest reply answers an agent request
- **WHEN** the `acme` manifest has a `[[reply]]` for `_acme/workspace/query` with `result = {buffers = []}`, a user runs `qmacp --use-ext acme prompt s1 hi`, and the agent sends that request
- **THEN** qmacp answers with result `{"buffers":[]}`

#### Scenario: Command-line responder wins over the manifest
- **WHEN** the same command also has `--reply-error '_acme/workspace/query=-32000:off'`
- **THEN** qmacp answers with error -32000

#### Scenario: Reply with two outcomes is rejected
- **WHEN** a manifest loaded with `--ext` has a `[[reply]]` with both `result` and `error`
- **THEN** qmacp exits 1 naming the file and `reply`

### Requirement: The embedded QueryMT manifest covers untyped extension methods

The embedded `querymt` manifest SHALL provide commands for QueryMT extension methods without a typed qmacp command, including worktree, schedule, auth status, agents, undo/redo/undoStack, history, toolContent, modelInfo, remote sessions and mesh status/invite methods. Each command SHALL be gated on `_querymt/capabilities` advertising its method. Existing typed commands and their output SHALL stay unchanged.

#### Scenario: Embedded worktree list command
- **WHEN** the server advertises `querymt/worktree/list` and a user runs `qmacp ext querymt worktree list`
- **THEN** the server receives `_querymt/worktree/list` and stdout is the verbatim result

#### Scenario: Typed pin command output is unchanged
- **WHEN** a user runs `qmacp pin s1` against a server that supports pins
- **THEN** stdout and requests are the same as before this change

### Requirement: A manifest can declare method discovery

`[discovery]` is optional. It SHALL define `discovery.method` (string, required: a wire method called with params `{}`) and `discovery.methods` (required JSON pointer to an array of method names in the result). It MAY define `discovery.notifications` (JSON pointer to an array of names, default none). qmacp SHALL call it only for `ext list`. The embedded `querymt` manifest SHALL declare `_querymt/capabilities` this way.

#### Scenario: Third-party discovery is listed under its namespace
- **WHEN** the `acme` manifest declares `[discovery]` with `method = "_acme/capabilities"` and `methods = "/methods"`, and the agent answers `{"methods":["acme/sync"]}`
- **THEN** `qmacp ext list` reports `acme/sync` under `discovered.acme.methods`

#### Scenario: Discovery is not called by other commands
- **WHEN** the same manifest is loaded and a user runs `qmacp ext acme sync`
- **THEN** the agent receives no `_acme/capabilities` request unless the command's own gate names it

### Requirement: Extension discovery lists every known source

`qmacp ext list` SHALL print one JSON object with:

- `commands`: every loaded manifest command, with namespace, name, method, kind and source file or `embedded`.
- `advertised`: every `_meta` key in the agent's initialize result, with its JSON pointer and value.
- `discovered`: one entry per namespace that declares `[discovery]`.
- `skipped`: manifests that were not loaded.

A `discovered` entry SHALL be `null` when the agent answers `-32601`, and `{"error": …}` for another RPC error.

#### Scenario: ACP-standard advertised extension is listed
- **WHEN** the agent's initialize result has `agentCapabilities._meta = {"com.example/workspace": true}`
- **THEN** `advertised` contains `{"key":"com.example/workspace","pointer":"/agentCapabilities/_meta/com.example~1workspace","value":true}`

#### Scenario: Agent without the discovery method is listed as null
- **WHEN** the agent answers `_querymt/capabilities` with `-32601`
- **THEN** `ext list` exits 0 with `discovered.querymt` equal to `null`

#### Scenario: Failing discovery is reported per namespace
- **WHEN** the agent answers `_querymt/capabilities` with error -32603
- **THEN** `ext list` exits 0 and `discovered.querymt.error.code` is -32603

### Requirement: Discovered methods report manifest coverage

Each method in a `discovered` entry SHALL say whether a loaded manifest command covers it. A discovered name and a command's `method` SHALL count as the same when they are equal after removing one leading `_` from each.

#### Scenario: Coverage is reported per method
- **WHEN** the server advertises `querymt/worktree/list` and `querymt/new/thing`, and only the first has a manifest command (with method `_querymt/worktree/list`)
- **THEN** `discovered.querymt.methods` marks `querymt/worktree/list` covered and `querymt/new/thing` not covered

### Requirement: Manifests can be inspected offline

`qmacp ext list --offline` SHALL print `commands` and `skipped` only. `qmacp ext describe NAMESPACE NAME…` SHALL print one command's definition (method, kind, args, params template, requires, unwrap, source) as one JSON object. Neither SHALL connect to an agent. An unknown command SHALL be a usage error.

#### Scenario: Describe works offline
- **WHEN** a user runs `qmacp --agent ws://127.0.0.1:1/ ext describe querymt worktree list`
- **THEN** it prints the definition and exits 0 without attempting a connection

#### Scenario: Offline list does not connect
- **WHEN** a user runs `qmacp --agent ws://127.0.0.1:1/ ext list --offline`
- **THEN** it prints `commands` and `skipped`, exits 0, and attempts no connection
