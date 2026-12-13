# Spec Delta

## Purpose

Defines the ACP extension methods and notifications through which clients open, attach to, use and close session terminals, independent of where the session is hosted.

## ADDED Requirements

### Requirement: Terminal support is advertised
When terminals are available, `querymt/capabilities` SHALL report `session_terminals_version: 1`. Its `methods` SHALL list `querymt/terminal/` followed by `open`, `list`, `attach`, `detach`, `input`, `resize`, `read` and `close`. Its `notifications` SHALL list `querymt/terminal/output`, `querymt/terminal/exited` and `querymt/terminal/changed`. With `terminal.enabled = false` or on a host without terminal support, none of these SHALL be advertised. Clients MAY send the methods with a leading `_`.

#### Scenario: Capabilities list the terminal methods
- **WHEN** a client calls `querymt/capabilities` on a Linux host with default configuration
- **THEN** the response has `session_terminals_version: 1` and lists all eight terminal methods and three terminal notifications

#### Scenario: Disabled host advertises no terminal support
- **WHEN** a client calls `querymt/capabilities` on a host with `terminal.enabled = false`
- **THEN** the response has no `session_terminals_version` and lists no terminal methods or notifications

### Requirement: Opening a terminal attaches the caller
`querymt/terminal/open` SHALL take `sessionId`, `cols` and `rows`. On success it SHALL return the terminal summary and the same attachment result as `querymt/terminal/attach`, and the calling connection SHALL be attached to the new terminal.

#### Scenario: Open returns an attached terminal
- **WHEN** a client calls `querymt/terminal/open` for a local session with 100 columns and 30 rows
- **THEN** the result contains a running terminal summary with `node.local = true`, `cols = 100`, `rows = 30` and offset 0, and the client receives the shell's prompt as `querymt/terminal/output` notifications

### Requirement: Terminal summaries name where and how a terminal runs
A terminal summary SHALL contain:
- `terminalId`, `sessionId`, `title`, `cwd`;
- `node` (`id`, `label`, `local`): the node the shell runs on;
- `state` (`running` or `exited`) and `exit` (null while running, else `code`, `signal`, `reason`);
- `cols`, `rows`, `createdAt`, `attachedClients`;
- `openedBy`: `local` or a peer ID. A mesh peer sees only its own terminals, reported as `self`.

#### Scenario: Open names the remote node
- **WHEN** a client of node A opens a terminal for a session hosted by peer B labelled `dev-gpu`
- **THEN** the summary's `node` has B's ID, label `dev-gpu` and `local = false`

### Requirement: Attach returns a starting point for output
`querymt/terminal/attach` SHALL take `sessionId`, `terminalId` and an optional `since` offset. It SHALL return:
- `offset`: where following output starts;
- `resync`: base64, present when the client must reset its emulator and apply it before that output;
- `cols`, `rows` and `state`.

Attaching an already attached connection SHALL replace its previous attachment to that terminal. `querymt/terminal/detach` SHALL stop output to the connection without affecting the terminal.

#### Scenario: Attach without an offset returns a resync
- **WHEN** a connection attaches to a running terminal without `since`
- **THEN** the result contains a `resync` and the offset it corresponds to, and later output notifications continue from that offset

#### Scenario: Detach stops output only for that connection
- **WHEN** one of two attached connections calls `querymt/terminal/detach`
- **THEN** that connection receives no further output for the terminal, and the other connection and the shell are unaffected

### Requirement: Output notifications go only to attached connections
`querymt/terminal/output` SHALL carry `sessionId`, `terminalId`, `offset`, base64 `data` and an optional `resync: true`. It SHALL be sent only to connections attached to that terminal. For one connection, the `offset` of each notification SHALL equal the previous notification's offset plus the length of its data, unless the notification is a resync. `querymt/terminal/exited` SHALL carry `sessionId`, `terminalId` and `exit`, and SHALL be sent to attached connections after the last output.

#### Scenario: Unattached connection receives no terminal output
- **WHEN** two connections have the same session open and only one is attached to its terminal
- **THEN** only the attached connection receives `querymt/terminal/output`

#### Scenario: Output offsets are contiguous
- **WHEN** a connection receives output notifications for a terminal without a resync in between
- **THEN** each notification's offset equals the previous offset plus the previous data length

#### Scenario: Exit follows the last output
- **WHEN** the shell prints `bye` and exits with code 0
- **THEN** attached connections receive the output containing `bye` before `querymt/terminal/exited` with code 0 and reason `shell_exited`

### Requirement: Terminal list and change notifications
`querymt/terminal/list` SHALL return the summaries of the session's running and retained exited terminals that the caller may see. When a terminal of a session opens, exits, is removed or changes title, the host SHALL send `querymt/terminal/changed` with the `sessionId` to every connection that has that session open or is attached to one of its terminals.

#### Scenario: Changed notification on open and exit
- **WHEN** connection X has a session open and connection Y opens a terminal for it, and the terminal later exits
- **THEN** X receives `querymt/terminal/changed` for the session after the open and after the exit, and a following list shows the new state

### Requirement: Input, resize and close requests
`querymt/terminal/input` SHALL take `sessionId`, `terminalId`, an integer `seq` and base64 `data`, and SHALL return `applied` with the sequence number. Sequence numbers SHALL be scoped to the calling connection and terminal. Neither input nor `querymt/terminal/resize`, which takes `cols` and `rows`, SHALL require the connection to be attached. `querymt/terminal/close` SHALL return the terminal's `exit` after its process group has ended.

#### Scenario: Input without attaching
- **WHEN** a connection that is not attached to a terminal sends `querymt/terminal/input` with `ls` and a carriage return
- **THEN** the shell runs `ls`, the request returns `applied`, and that connection receives no output notifications

#### Scenario: Close returns the exit
- **WHEN** a client closes a running terminal
- **THEN** the result contains an exit with reason `closed` and the terminal is no longer `running` in a following list

### Requirement: Read returns terminal text without attaching
`querymt/terminal/read` with `mode` `screen` or `scrollback` SHALL return:
- `text`: the visible screen or the scrollback followed by the screen, as plain UTF-8 lines with trailing spaces trimmed and no escape sequences;
- `cursor` (`row`, `col`);
- the current `offset` and `state`.

It SHALL NOT attach the connection and SHALL answer without waiting for new output.

#### Scenario: Read the screen of a running program
- **WHEN** a terminal shows a prompt after `printf 'a\nb\n'` and a client reads it with `mode = "screen"`
- **THEN** `text` contains the lines `a` and `b` followed by the prompt line, and contains no escape sequences

### Requirement: Read returns buffered output since an offset
`querymt/terminal/read` with `mode = "output"` and an optional `since` offset SHALL return, as base64 `data`, the raw output the replay buffer holds from `since` up to the current offset. It SHALL also return `from` (offset of the first returned byte), `offset` (the current offset) and `state`. It SHALL NOT attach the connection and SHALL answer without waiting for new output.

#### Scenario: Read output since an offset
- **WHEN** a terminal's offset is 500, the user runs `echo ok`, and a client reads with `mode = "output"` and `since = 500`
- **THEN** `data` holds the bytes produced after offset 500, including `ok`, `from` is 500, `truncated` is `false`, and the reply does not wait for further output

### Requirement: Output reads report truncation
Without `since`, or when `since` is older than the replay buffer, an output read SHALL start `data` at the oldest buffered byte and SHALL set `truncated` to `true`. A `since` at or past the current offset SHALL return no data.

#### Scenario: Read output from an offset no longer buffered
- **WHEN** a client reads with `mode = "output"` and a `since` older than the replay buffer
- **THEN** `data` starts at the oldest buffered byte, `from` names that offset and `truncated` is `true`

### Requirement: Terminal errors are typed
Terminal methods SHALL fail with an ACP error whose `data.code` is one of:
- `terminal_disabled`, `terminal_unsupported`;
- `session_not_found`, `no_workspace`;
- `terminal_not_found`;
- `terminal_limit`;
- `access_denied`;
- `invalid_size`, `input_too_large`;
- `spawn_failed`.

The code SHALL be the same whether the session is local or hosted by a mesh peer.

#### Scenario: Unknown terminal
- **WHEN** a client attaches to a terminal ID that does not exist
- **THEN** the request fails with `data.code = "terminal_not_found"`

#### Scenario: Remote denial uses the same code
- **WHEN** a client of node A opens a terminal for a session hosted by peer B, and B's grant to A does not allow Shell
- **THEN** the request fails with `data.code = "access_denied"`

### Requirement: Connection close detaches without closing terminals
When an ACP connection closes, the host SHALL detach it from every terminal and SHALL NOT close any terminal because of it.

#### Scenario: Closing the ACP connection keeps the terminal
- **WHEN** the only connection attached to a running terminal closes and a new connection lists the session's terminals
- **THEN** the terminal is listed as `running` with `attachedClients = 0`

### Requirement: Client-side ACP terminals are unaffected
These methods SHALL NOT change the handling of ACP's client terminal capability. An agent SHALL NOT send `terminal/*` requests to a client that advertises `terminal: false`.

#### Scenario: Client terminal capability stays off
- **WHEN** QueryMT Desktop initializes with `clientCapabilities.terminal = false` and opens a session terminal
- **THEN** the agent sends the client no ACP `terminal/*` request
