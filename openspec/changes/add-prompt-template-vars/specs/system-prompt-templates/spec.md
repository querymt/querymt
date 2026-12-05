# Spec Delta

## Purpose

Lets profile authors use their own values (literal text, environment variables, files and command output) in system prompt templates through `[agent.vars]`, without changing or rebuilding QueryMT.

## ADDED Requirements

### Requirement: Agents declare template variables in `[agent.vars]`
An agent configuration SHALL accept `[agent.vars]`, a table from variable name to source. The default SHALL be an empty table. A name SHALL match `[A-Za-z_][A-Za-z0-9_]*` and be at most 64 characters. Any other name SHALL be a load error naming it.

#### Scenario: Config without vars loads unchanged
- **WHEN** an `[agent]` configuration has no `vars` key
- **THEN** the configuration loads
- **AND** system prompts render exactly as before

#### Scenario: Invalid var name is rejected
- **WHEN** `[agent.vars]` declares the name `my-team`
- **THEN** loading fails with an error naming `my-team`

#### Scenario: Over-long var name is rejected
- **WHEN** `[agent.vars]` declares a name of 65 letters
- **THEN** loading fails with an error naming that name

### Requirement: A var has exactly one source
Each `[agent.vars]` value SHALL be one of:
- a string (literal text)
- `{ env = "<NAME>", default = "<text>" }`, where `default` is optional
- `{ file = "<path>" }`
- `{ command = "<shell command>", timeout_sec = <int> }`, where `timeout_sec` is optional, defaults to 5 and must be 1 to 60

A table with none or several of `env`, `file`, `command`, an unknown key, or a `timeout_sec` outside 1–60 SHALL be a load error naming the variable.

#### Scenario: Each source shape loads
- **WHEN** `[agent.vars]` declares `team = "platform"`, `jira = { env = "JIRA_PROJECT", default = "PLAT" }`, `conventions = { file = "prompts/conventions.md" }` and `branch = { command = "git branch --show-current", timeout_sec = 2 }`
- **THEN** the configuration loads

#### Scenario: Var with two sources is rejected
- **WHEN** `[agent.vars]` declares `x = { env = "X", command = "echo x" }`
- **THEN** loading fails with an error naming `x`

#### Scenario: Var with no source is rejected
- **WHEN** `[agent.vars]` declares `x = {}`
- **THEN** loading fails with an error naming `x`

#### Scenario: Var with an unknown key is rejected
- **WHEN** `[agent.vars]` declares `x = { env = "X", fallback = "y" }`
- **THEN** loading fails with an error naming `x` and `fallback`

#### Scenario: Out-of-range command timeout is rejected
- **WHEN** `[agent.vars]` declares `x = { command = "echo x", timeout_sec = 0 }`
- **THEN** loading fails with an error naming `x` and `timeout_sec`

### Requirement: File sources resolve against the config file's folder
A relative `file` path SHALL resolve against the folder of the config file that declares it, and a leading `~` SHALL expand to the user's home folder. A config loaded from inline TOML (with no file) that declares a `file` var SHALL fail to load, naming the variable.

#### Scenario: Relative file path is read next to the profile
- **WHEN** a profile at `/p/coder.toml` declares `conventions = { file = "prompts/conventions.md" }` and a session whose prompt uses `{{ vars.conventions }}` is created
- **THEN** the prompt contains the text of `/p/prompts/conventions.md`

#### Scenario: Home-relative file path is expanded
- **WHEN** a profile at `/p/coder.toml` declares `notes = { file = "~/notes.md" }`
- **THEN** the var reads `notes.md` in the user's home folder, not `/p/~/notes.md`

#### Scenario: File var in an inline config is rejected
- **WHEN** an inline TOML config declares `x = { file = "notes.md" }`
- **THEN** loading fails with an error naming `x`

### Requirement: Templates reference vars as `vars.<name>`
System prompt templates SHALL read a declared variable as `{{ vars.<name> }}`. Config-load validation SHALL accept `vars.<name>` for each name declared for that agent and SHALL reject any other `vars.*` name with an error naming it. Using `vars` on its own (for example `{% for k, v in vars | items %}`) SHALL be accepted. A subscript on `vars` (for example `vars["team"]`) SHALL be a load error.

#### Scenario: Declared var passes validation
- **WHEN** `[agent.vars]` declares `team` and the system prompt contains `Team: {{ vars.team }}`
- **THEN** the configuration loads

#### Scenario: Undeclared var fails validation
- **WHEN** the system prompt contains `{{ vars.teem }}` and `[agent.vars]` does not declare `teem`
- **THEN** loading fails with an error naming `vars.teem`

#### Scenario: Subscript access to vars is rejected
- **WHEN** `[agent.vars]` declares `team` and the system prompt contains `{{ vars["team"] }}`
- **THEN** loading fails with an error that names the subscript on `vars` and points to `vars.team`

#### Scenario: Prompt file referencing a var is validated
- **WHEN** a `{ file = "prompts/system.md" }` system part contains `{{ vars.branch }}` and `branch` is not declared
- **THEN** loading fails with an error naming `vars.branch` and the prompt file

### Requirement: Vars are resolved once at session creation
When a session is created, the agent SHALL resolve each var its rendered system prompts reference, at most once, and SHALL NOT resolve any var they do not reference. Literal values SHALL be used as written. `env` values SHALL be read from the agent process's environment at that moment. `file` values SHALL be read at that moment. The rendered prompt SHALL stay fixed for the session's lifetime. A new session SHALL resolve again.

#### Scenario: Environment var is read at session creation
- **WHEN** `jira = { env = "JIRA_PROJECT" }` is declared, the configuration is loaded while `JIRA_PROJECT` is unset, and `JIRA_PROJECT` is `ALPHA` when a session is created
- **THEN** the configuration loads
- **AND** the session's system prompt contains `ALPHA`

#### Scenario: Unreferenced command var never runs
- **WHEN** `slow = { command = "touch marker" }` is declared and no system prompt of the agent references `vars.slow`
- **THEN** creating a session does not create `marker`

#### Scenario: Iterating all vars resolves all of them
- **WHEN** a system prompt iterates `vars` and three vars are declared
- **THEN** all three are resolved and rendered

#### Scenario: Var referenced twice is resolved once
- **WHEN** `count = { command = "echo x >> runs.log" }` is declared and two system prompt parts of the agent both contain `{{ vars.count }}`
- **THEN** creating one session appends exactly one line to `runs.log` in the session's working directory

### Requirement: Command sources run in the session's working directory
A `command` var SHALL run through the platform shell, as hook commands do, in the session's working directory. When the session has no working directory, it SHALL run in the agent process's working directory, the same directory `{{ cwd }}` shows. The environment SHALL include `QMT_PROFILE_DIR` when the config came from a file. Its value SHALL be standard output, with stderr ignored.

#### Scenario: Command sees the session directory
- **WHEN** `here = { command = "pwd" }` is declared and a session is created with working directory `/work/repo`
- **THEN** `{{ vars.here }}` renders `/work/repo`

#### Scenario: Command without a session directory runs in the process directory
- **WHEN** `here = { command = "pwd" }` is declared and a session is created without a working directory
- **THEN** `{{ vars.here }}` renders the agent process's working directory

#### Scenario: Command sees the profile folder
- **WHEN** a profile at `/p/coder.toml` declares `dir = { command = "printf %s \"$QMT_PROFILE_DIR\"" }` and a session whose prompt uses `{{ vars.dir }}` is created
- **THEN** `{{ vars.dir }}` renders `/p`

#### Scenario: Command runs on Windows through the platform shell
- **WHEN** a `command` var is resolved on Windows
- **THEN** it runs through the same shell that hook commands use on Windows

### Requirement: Resolved values are trimmed, capped and inserted as plain text
A value read from a file or command SHALL be a failure when it is longer than 65,536 bytes, measured before trimming. Otherwise its trailing whitespace SHALL be removed. Every value SHALL be inserted as plain text: template syntax inside it SHALL NOT be evaluated, and `${VAR}` text in a file or command value SHALL NOT be interpolated.

#### Scenario: Trailing newline is trimmed
- **WHEN** `branch = { command = "git branch --show-current" }` prints `main\n`
- **THEN** `[{{ vars.branch }}]` renders `[main]`

#### Scenario: Template syntax in a value is not evaluated
- **WHEN** a `file` var's file contains `{{ cwd }}`
- **THEN** the rendered prompt contains the literal text `{{ cwd }}`

#### Scenario: Var file content is not interpolated
- **WHEN** a `file` var's file contains `${HOME}`
- **THEN** the rendered prompt contains the literal text `${HOME}`

#### Scenario: Oversized value is a failure
- **WHEN** a `command` var prints 70,000 bytes
- **THEN** the var is undefined for that session and a warning is logged

### Requirement: A failed source leaves the var undefined
A source SHALL fail when:
- the `env` variable is unset and no `default` is given
- the file is not a regular file, cannot be read within 5 seconds, or is not UTF-8
- the command cannot start, exits non-zero, does not finish within `timeout_sec`, or prints non-UTF-8 output
- the value exceeds the size cap

A failed var SHALL be undefined in the template and the agent SHALL log a warning naming it. Session creation SHALL continue.

#### Scenario: Unset env var uses its default
- **WHEN** `jira = { env = "JIRA_PROJECT", default = "PLAT" }` is declared and `JIRA_PROJECT` is unset
- **THEN** `{{ vars.jira }}` renders `PLAT`

#### Scenario: Unset env var without a default leaves the var undefined
- **WHEN** `jira = { env = "JIRA_PROJECT" }` is declared, `JIRA_PROJECT` is unset and the prompt contains `{{ vars.jira | default("none") }}`
- **THEN** the session is created and the prompt contains `none`
- **AND** a warning naming `jira` is logged

#### Scenario: Failing command falls back through the default filter
- **WHEN** `branch = { command = "exit 3" }` is declared and the prompt contains `{{ vars.branch | default("none") }}`
- **THEN** the session is created and the prompt contains `none`
- **AND** a warning naming `branch` is logged

#### Scenario: Timed-out command does not block the session
- **WHEN** `slow = { command = "sleep 30", timeout_sec = 1 }` is referenced
- **THEN** the session is created within about one second plus normal setup time
- **AND** `vars.slow` is undefined

#### Scenario: Missing file leaves the var undefined
- **WHEN** `conventions = { file = "missing.md" }` is referenced and the file does not exist
- **THEN** the session is created, `vars.conventions` is undefined and a warning naming `conventions` is logged

#### Scenario: Non-regular file leaves the var undefined
- **WHEN** `conventions = { file = "prompts" }` is referenced and `prompts` is a directory
- **THEN** the session is created, `vars.conventions` is undefined and a warning naming `conventions` is logged

#### Scenario: Non-UTF-8 command output is a failure
- **WHEN** `raw = { command = "printf '\\377'" }` is referenced
- **THEN** the session is created, `vars.raw` is undefined and a warning naming `raw` is logged

### Requirement: A stopped command is killed
A `command` var that does not finish within `timeout_sec`, or prints more than the size cap, SHALL be killed without waiting for it to end. On Unix every process the command started SHALL be killed with it. On Windows only the shell process SHALL be killed.

#### Scenario: Timed-out command's processes are killed
- **WHEN** `slow = { command = "sleep 30 | cat", timeout_sec = 1 }` is referenced on Unix and the session has been created
- **THEN** neither the `sleep` nor the `cat` process is still running

#### Scenario: Endless output stops the command
- **WHEN** `noisy = { command = "yes", timeout_sec = 30 }` is referenced on Unix
- **THEN** the session is created well before 30 seconds have passed
- **AND** `vars.noisy` is undefined and the `yes` process is no longer running

### Requirement: Delegates inherit and override vars
A `[[delegates]]` entry SHALL accept `vars` with the same shape and rules as `[agent.vars]`. A delegate's templates SHALL see the agent's vars together with its own, and its own SHALL win on a name clash. Validation of a delegate's prompts SHALL use that combined set of names.

#### Scenario: Delegate sees agent vars
- **WHEN** `[agent.vars]` declares `team = "platform"` and delegate `coder`'s system prompt contains `{{ vars.team }}`
- **THEN** the configuration loads and `coder`'s sessions render `platform`

#### Scenario: Delegate var overrides agent var
- **WHEN** `[agent.vars]` declares `team = "platform"` and delegate `coder` declares `vars = { team = "tools" }`
- **THEN** `coder`'s sessions render `tools` for `{{ vars.team }}`
- **AND** the root agent's sessions render `platform`

#### Scenario: Delegate-only var is not visible to the root agent
- **WHEN** only delegate `coder` declares `ticket` and the root agent's prompt contains `{{ vars.ticket }}`
- **THEN** loading fails with an error naming `vars.ticket`

### Requirement: Vars need an `[agent]` configuration
`vars` SHALL be accepted only in `[agent]` configurations and their `[[delegates]]` entries. A deprecated `[quorum]` / `[planner]` configuration whose delegate declares `vars` SHALL fail to load with an error naming the delegate and `[agent]`.

#### Scenario: Quorum delegate with vars is rejected
- **WHEN** a `[quorum]` configuration has a `[[delegates]]` entry `coder` with `vars = { team = "x" }`
- **THEN** loading fails with an error naming `coder` and `[agent]`

### Requirement: Only the loaded configuration declares and reads vars
Vars SHALL come only from the agent configuration or profile the user loads. `.agents` protocol profiles, other repository-discovered agents and agents added through `querymt/agents/add` SHALL NOT declare vars and SHALL NOT receive the configuration's vars: `vars.*` is undefined in their prompts and renders as empty text. An `agents/add` request whose agent has `vars` SHALL be refused with an error naming the agent.

#### Scenario: Protocol profile cannot read config vars
- **WHEN** `[agent.vars]` declares `token = { env = "API_TOKEN" }` and a `.agents/agents/helper/agent.md` body contains `Token: [{{ vars.token }}]`
- **THEN** the helper's session is created and its system prompt contains `Token: []`
- **AND** the system prompt does not contain the value of `API_TOKEN`

#### Scenario: Client-added agent with vars is refused
- **WHEN** a `querymt/agents/add` request adds a local agent `helper` with `vars = { team = "x" }`
- **THEN** the request fails with an invalid-params error naming `helper`
- **AND** the roster is unchanged

#### Scenario: Client-added agent cannot read config vars
- **WHEN** `[agent.vars]` declares `token = { env = "API_TOKEN" }` and a `querymt/agents/add` request adds `helper` whose system prompt contains `{{ vars.token }}`
- **THEN** `helper` is added
- **AND** the system prompts of its sessions do not contain the value of `API_TOKEN`
