# Spec Delta

## Purpose

Defines `qmacp terminal`, non-blocking commands that open, drive, read and close session terminals from scripts and agents, with the same authority as other ACP clients. Each command returns as soon as the server answers; none attaches interactively or waits for output.

## ADDED Requirements

### Requirement: Terminal commands require advertised support
Every `qmacp terminal` command SHALL check that the server advertises `session_terminals_version: 1` and the specific method before sending a terminal request. Without support it SHALL exit nonzero with a JSON error and send nothing.

#### Scenario: Terminal commands on a server without support
- **WHEN** `qmacp terminal open SESSION` runs against a server that does not advertise terminals
- **THEN** qmacp exits nonzero with an `unsupported` JSON error and sends no `querymt/terminal/open` request

### Requirement: Terminal commands do not block
`qmacp terminal` SHALL offer only `open`, `list`, `send`, `read`, `output` and `close`. Each SHALL send its request, print the JSON result and exit, without waiting for terminal output, reading from a local terminal or entering raw mode. qmacp SHALL NOT offer an interactive attach.

#### Scenario: No interactive attach
- **WHEN** a user runs `qmacp terminal attach SESSION TERMINAL`
- **THEN** qmacp rejects it as an unknown subcommand and sends no request

### Requirement: Open, list and close
- `qmacp terminal open SESSION [--cols N] [--rows N]` SHALL open a terminal (default 120 columns and 40 rows) and print its summary as JSON, including `terminalId` and `node`. The terminal SHALL keep running after qmacp exits.
- `qmacp terminal list SESSION` SHALL print the session's terminal summaries.
- `qmacp terminal close SESSION TERMINAL` SHALL print the exit after the terminal has ended.

#### Scenario: Open prints the terminal and leaves it running
- **WHEN** a script runs `qmacp terminal open SESSION` and then `qmacp terminal list SESSION`
- **THEN** the first command prints a summary with a `terminalId`, and the list shows that terminal as `running`

#### Scenario: Close prints the exit
- **WHEN** a script runs `qmacp terminal close SESSION TERMINAL` for a running terminal
- **THEN** qmacp prints an exit with reason `closed` and exits 0

### Requirement: Send input
`qmacp terminal send SESSION TERMINAL TEXT... [--enter]` SHALL send the joined text as input, followed by a carriage return with `--enter`. `-` SHALL read raw bytes from stdin instead. The command SHALL print the input acknowledgement and the terminal's offset at the time of the acknowledgement. It SHALL NOT retry with a new sequence number after an unknown outcome.

#### Scenario: Send a command line
- **WHEN** a script runs `qmacp terminal send SESSION TERMINAL ls -la --enter`
- **THEN** the shell receives `ls -la` followed by a carriage return once, and qmacp exits without waiting for the command's output

#### Scenario: Send raw bytes from stdin
- **WHEN** a script pipes the bytes `\x03` into `qmacp terminal send SESSION TERMINAL -`
- **THEN** the shell receives Ctrl+C and the running program is interrupted

### Requirement: Read the screen
`qmacp terminal read SESSION TERMINAL [--scrollback]` SHALL print the plain-text screen, or the scrollback and screen, with the cursor, offset and state as JSON.

#### Scenario: Read the screen as text
- **WHEN** a terminal shows the output of `echo ready` and a script runs `qmacp terminal read SESSION TERMINAL`
- **THEN** qmacp prints JSON whose `text` contains `ready` and no escape sequences

### Requirement: Read buffered output
`qmacp terminal output SESSION TERMINAL [--since OFFSET]` SHALL print the output the host has buffered since `OFFSET`, or all buffered output without it. The output is printed as lossy UTF-8 `text`, with `from`, `next_offset`, `truncated` and the state. It SHALL return immediately with whatever is buffered, which MAY be empty.

#### Scenario: Poll output after a command
- **WHEN** a script runs `send ... make test --enter`, notes the offset it printed, and later runs `qmacp terminal output SESSION TERMINAL --since OFFSET` twice
- **THEN** each call returns at once with the output produced since its `--since` offset and a `next_offset` to use in the next call

#### Scenario: Nothing new to read
- **WHEN** a script runs `qmacp terminal output SESSION TERMINAL --since OFFSET` with the terminal's current offset while the shell is idle
- **THEN** qmacp prints empty `text` with `next_offset` equal to `OFFSET` and exits 0

### Requirement: Terminal errors are reported as JSON
A terminal command that fails SHALL exit nonzero and print a JSON error containing the server's `data.code`, the session ID and, when known, the terminal ID.

#### Scenario: Unknown terminal error
- **WHEN** `qmacp terminal read SESSION 00000000-0000-0000-0000-000000000000` names no existing terminal
- **THEN** qmacp exits nonzero with a JSON error whose code is `terminal_not_found`
