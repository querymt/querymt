# Spec Delta

## Purpose

Lets the user of a session run an interactive shell in that session's workspace on the node that hosts the session, local or on a mesh peer. Terminals are authorized by the host owner's ACP access and the existing mesh Shell grant, outlive the clients viewing them, and are never visible to the model.

## ADDED Requirements

### Requirement: Terminals start in the session's workspace
A terminal SHALL start its shell on a pseudo-terminal in its session's working directory, which is the managed worktree for a worktree session. Each terminal SHALL have a host-assigned UUID and SHALL belong to exactly one session for its lifetime. A session without a working directory SHALL NOT get a terminal.

#### Scenario: Terminal for a local session starts in its workspace
- **WHEN** a client opens a terminal for a session hosted by its `qmtcode` with working directory `/work/app`, and runs `pwd`
- **THEN** the shell prints `/work/app`

#### Scenario: Terminal for a worktree session starts in the worktree
- **WHEN** a client opens a terminal for a session that runs in a managed worktree
- **THEN** the shell's working directory is the worktree path, not the repository checkout it was created from

#### Scenario: Session without a working directory has no terminal
- **WHEN** a client opens a terminal for a session that has no working directory
- **THEN** the request fails with `no_workspace` and no process is started

### Requirement: Terminals run on the node that hosts the session
The node that hosts a session SHALL run that session's terminals. When the session is hosted by a mesh peer, the attaching agent SHALL forward terminal operations and output between its clients and the host. It SHALL NOT start a shell on its own node.

#### Scenario: Terminal for a remote session runs on the session's host
- **WHEN** a client of node A opens a terminal for a session hosted by mesh peer B and runs `hostname`
- **THEN** the shell runs on B, prints B's hostname, and no shell process is started on A

### Requirement: Terminal shell selection
A terminal SHALL run `terminal.shell` when configured. Otherwise it SHALL run the host user's `$SHELL` as an interactive login shell, or `/bin/sh` when `$SHELL` is unset. A shell that cannot be started SHALL fail the open with `spawn_failed` and SHALL leave no terminal behind.

#### Scenario: Configured shell is used
- **WHEN** the host sets `terminal.shell = ["/bin/bash", "--norc"]` and a client opens a terminal
- **THEN** the terminal runs `/bin/bash --norc` regardless of `$SHELL`

#### Scenario: Shell cannot start
- **WHEN** `terminal.shell = ["/nonexistent/shell"]` and a client opens a terminal
- **THEN** the open fails with `spawn_failed` and no terminal is listed for the session

### Requirement: Terminal process environment
The shell SHALL run as the `qmtcode` process user, in a new process session with the pseudo-terminal as its controlling terminal. Its environment SHALL be the `qmtcode` environment plus `TERM=xterm-256color`, `COLORTERM=truecolor`, `QMT_SESSION_ID` (the session ID) and `QMT_TERMINAL_ID` (the terminal ID).

#### Scenario: Terminal exports its session identity
- **WHEN** a client opens a terminal and runs `echo $QMT_SESSION_ID $TERM`
- **THEN** the output is the session's ID followed by `xterm-256color`

### Requirement: Terminals keep running without clients
A terminal SHALL keep running while no client is attached. Any authorized client SHALL be able to attach to a running or exited terminal at any time.

#### Scenario: Client disconnect keeps the shell running
- **WHEN** a client starts `sleep 600; echo done` in a terminal and its connection closes
- **THEN** the shell process keeps running and the terminal is still listed as `running`

### Requirement: Attaching shows the current screen
A client that attaches without a known offset SHALL receive the terminal's current screen, followed by live output. The screen includes the alternate screen, cursor position, colours, modes and up to `terminal.scrollback_lines` lines of scrollback.

#### Scenario: Reattach shows the current screen of a full-screen program
- **WHEN** `top` is running in a terminal that has produced more output than the replay buffer holds, and a new client attaches without an offset
- **THEN** the client's screen after applying the resync matches the host's screen cell for cell, including the alternate screen

### Requirement: Several clients can share a terminal
Several clients MAY be attached to one terminal at once. Each SHALL receive all output, and input from any of them SHALL reach the same shell.

#### Scenario: Two clients share one terminal
- **WHEN** QueryMT Desktop and the web build are both attached to a terminal and the web build sends `echo hi` followed by Enter
- **THEN** both clients receive the echoed command and the `hi` output

### Requirement: Output is addressed by offset and resumes from the replay buffer
Terminal output SHALL be addressed by offset, the number of output bytes the terminal produced before a chunk. Each client SHALL receive output in offset order, without duplicates or gaps. A client that reattaches with an offset still in the host's replay buffer SHALL receive only the bytes after it. When the offset is no longer available, the host SHALL send a resync instead: a reset and the current screen with the offset it corresponds to.

#### Scenario: Reattach within the replay buffer gets only missing output
- **WHEN** a client last received output up to offset 1000, the terminal has since produced 200 bytes, and the client reattaches with `since = 1000`
- **THEN** the client receives exactly bytes 1000 to 1199 and no resync

#### Scenario: Reattach after the replay buffer moved on gets a resync
- **WHEN** a client reattaches with an offset older than the host's replay buffer
- **THEN** the client receives a resync that reproduces the current screen, followed by live output from the resync's offset

### Requirement: Slow clients never stall the shell
The host SHALL NOT pause reading the shell's output because a client is slow or disconnected. A client that falls too far behind SHALL be resynchronized when it resumes. Other clients SHALL be unaffected.

#### Scenario: Slow client does not stall the shell
- **WHEN** a client stops reading while `yes` runs in the terminal for 5 seconds
- **THEN** the shell keeps producing output, other attached clients keep receiving it, and the stalled client receives a resync when it resumes

### Requirement: Mesh delivery is ordered and repairs itself
Across the mesh, the attaching agent SHALL deliver output batches in offset order and SHALL drop duplicate batches. A gap that remains SHALL be repaired by reattaching from the last delivered offset, not by ending the terminal.

#### Scenario: Out-of-order mesh batches are delivered in order
- **WHEN** the session host sends output batches at offsets 0, 100 and 200, and the mesh delivers them to the attaching agent as 200, 0, 100
- **THEN** the client receives the bytes in offset order exactly once

#### Scenario: Lost mesh batch is repaired by reattaching
- **WHEN** an output batch from the session host is lost and later batches are held past the gap wait
- **THEN** the attaching agent reattaches from its last delivered offset and the client receives the missing bytes or a resync, and the terminal keeps running

### Requirement: Input is applied once and in order
Each client connection SHALL number its input requests to a terminal, whether or not it is attached. The host SHALL write input to the shell in request order and SHALL acknowledge each request. A retried request whose number was already applied SHALL be acknowledged without writing it again. One input request SHALL carry at most 64 KiB; a larger request SHALL be refused with `input_too_large` without writing any of it.

#### Scenario: Retried input is not typed twice
- **WHEN** a client resends input request 7 containing `make deploy` followed by Enter after a lost acknowledgement
- **THEN** the shell receives `make deploy` and Enter once, and both requests are acknowledged

#### Scenario: Oversized input is refused
- **WHEN** a client sends one input request of 100 KiB
- **THEN** the request fails with `input_too_large` and the shell receives none of it

### Requirement: The latest resize sets the terminal size
A terminal's size SHALL be the size from the most recent open, attach or resize request of any attached client. Columns and rows SHALL each be between 1 and 1000; other values SHALL be refused with `invalid_size` and the size SHALL be unchanged. A size change SHALL be delivered to the shell's foreground process as a window-size change.

#### Scenario: Resize reaches the running program
- **WHEN** a client resizes a terminal running `stty size` in a loop from 80x24 to 120x40
- **THEN** the program reports `40 120` after the resize

#### Scenario: Invalid size is refused
- **WHEN** a client requests a size of 0 columns
- **THEN** the request fails with `invalid_size` and the terminal keeps its previous size

### Requirement: Closing a terminal ends its process group
Closing a terminal SHALL send SIGHUP to its process group, then SIGKILL after 2 seconds if any process remains. The close SHALL report completion only after the shell has exited.

#### Scenario: Close terminates the process group
- **WHEN** a client closes a terminal whose shell started `sleep 600 &` and a foreground `sleep 600`
- **THEN** both `sleep` processes and the shell are gone when the close completes, and the terminal reports reason `closed`

### Requirement: Exited terminals stay readable for a while
An exited terminal SHALL report its exit code or signal and a reason of `shell_exited`, `closed`, `detached_timeout`, `session_deleted`, `access_revoked` or `shutdown`. It SHALL keep its final screen attachable for 10 minutes or until closed, and SHALL then be removed.

#### Scenario: Shell exit keeps the final screen
- **WHEN** a user types `exit 3` in a terminal and another client attaches within 10 minutes
- **THEN** the terminal is `exited` with code 3 and reason `shell_exited`, and the attaching client receives the final screen

### Requirement: Detached terminals time out
When `terminal.detached_timeout_secs` is nonzero, a running terminal that has had no attached client for that long SHALL be closed with reason `detached_timeout`.

#### Scenario: Detached terminal times out
- **WHEN** `terminal.detached_timeout_secs = 60` and a terminal has no attached client for 60 seconds
- **THEN** the terminal is closed with reason `detached_timeout`

### Requirement: Session and host lifecycle end terminals
Deleting a session SHALL close its terminals with reason `session_deleted`. A normal `qmtcode` shutdown SHALL close every terminal with reason `shutdown`. Unloading or archiving a session SHALL NOT end its terminals.

#### Scenario: Deleting the session closes its terminals
- **WHEN** a session with two running terminals is deleted
- **THEN** both terminals are closed with reason `session_deleted`

#### Scenario: Unloading the session keeps its terminals
- **WHEN** a session's actor is unloaded while one of its terminals runs a command
- **THEN** the command keeps running and the terminal remains listed and attachable

#### Scenario: Shutdown closes every terminal
- **WHEN** `qmtcode` shuts down normally with terminals running
- **THEN** every terminal's process group is terminated before `qmtcode` exits

### Requirement: Terminal limits
A host SHALL refuse to open more than `terminal.max_per_session` running terminals for one session, or more than `terminal.max_total` running terminals in total, with `terminal_limit`. Exited terminals SHALL NOT count toward either limit.

#### Scenario: Per-session limit is enforced
- **WHEN** `terminal.max_per_session = 1`, a session has one running terminal, and a client opens another for it
- **THEN** the open fails with `terminal_limit` and the running terminal is unaffected

#### Scenario: Host-wide limit is enforced
- **WHEN** `terminal.max_total = 2` and two sessions each have one running terminal
- **THEN** opening a terminal for a third session fails with `terminal_limit`

### Requirement: Host clients have the owner's authority over terminals
Every ACP client connected to a `qmtcode` SHALL be able to open terminals for sessions hosted there and list, attach to, use and close every terminal on that host, including terminals opened by mesh peers. When such a client acts on a session hosted by a mesh peer, the peer SHALL authorize the request as coming from the client's node.

#### Scenario: Host client manages a peer's terminal
- **WHEN** mesh peer B has opened a terminal on host A and a client connected to A lists the session's terminals
- **THEN** the list includes B's terminal marked as opened by B, and the client can attach to it and close it

### Requirement: Mesh peers need the Shell grant
A host SHALL serve a mesh peer's terminal request only while the peer's current effective grant allows Shell under the grant-aware sharing contract: Full access, or Custom with Shell On. A peer SHALL list, attach to, send input to, resize and close only terminals it opened. No mesh approval prompt SHALL be added for terminals.

#### Scenario: Custom peer with Shell On opens a terminal
- **WHEN** a peer with Custom access (Sessions, Filesystem and Shell On) opens a terminal for a session hosted on the granting node
- **THEN** the terminal starts without any approval prompt on the host

#### Scenario: Peer without Shell is refused
- **WHEN** a peer with Custom access (Sessions and Filesystem On, Shell Off) opens a terminal
- **THEN** the host refuses it with `access_denied` and starts no process

#### Scenario: Peer cannot reach another peer's terminal
- **WHEN** peer C, which has Shell access, attaches to or closes a terminal that peer B opened on the same host
- **THEN** the host refuses with `terminal_not_found` and C learns nothing about the terminal

### Requirement: Terminal IDs are checked against their session
A request whose terminal ID does not belong to the named session SHALL fail with `terminal_not_found`, for every requester.

#### Scenario: Terminal ID under the wrong session is refused
- **WHEN** a client names an existing terminal ID together with a different session ID
- **THEN** the request fails with `terminal_not_found`

### Requirement: Losing Shell access closes a peer's terminals
When a peer's effective grant stops allowing Shell, the host SHALL close every terminal that peer opened and SHALL notify their attached clients with reason `access_revoked`. This includes grant edits, default changes, the last LAN connection closing, and trust-token expiry. Terminals opened by other peers or host clients SHALL be unaffected.

#### Scenario: Revoking Shell closes the peer's terminals
- **WHEN** the host owner changes a peer's grant from Custom with Shell On to Shell Off while the peer has a terminal running `sleep 600`
- **THEN** the terminal's process group is terminated and the peer's attached clients receive an exit with reason `access_revoked`

#### Scenario: Revocation leaves other terminals running
- **WHEN** one peer loses Shell while a host client and another peer each have a running terminal on the same host
- **THEN** those two terminals keep running

### Requirement: Terminals are the user's, not the model's
Tool approval lists, pre-tool hooks and tool deny rules SHALL NOT apply to terminals. Terminal input and output SHALL NOT be added to the session transcript, the model's context, session events or the session database.

#### Scenario: Denied shell tool does not block the terminal
- **WHEN** the agent configuration denies the `shell` tool and a host client opens a terminal for a session
- **THEN** the terminal opens and runs commands

#### Scenario: Terminal activity is not in the session
- **WHEN** a user runs commands in a session's terminal and then reloads the session
- **THEN** the session history contains no terminal input or output, and the next model request contains none of it

### Requirement: Disabled and unsupported hosts
A host with `terminal.enabled = false` SHALL refuse every terminal request with `terminal_disabled`, from local clients and mesh peers. A Windows host SHALL refuse with `terminal_unsupported`. When the session is hosted by a peer without terminal support, the attaching agent SHALL report `terminal_unsupported` without trying another node.

#### Scenario: Terminals disabled on the host
- **WHEN** `terminal.enabled = false` and a client opens a terminal for a session hosted there
- **THEN** the request fails with `terminal_disabled`

#### Scenario: Session hosted by an older peer
- **WHEN** a client opens a terminal for a session hosted by a peer whose `qmtcode` has no terminal support
- **THEN** the request fails with `terminal_unsupported` and no shell starts on any node

#### Scenario: Windows host
- **WHEN** a client opens a terminal for a session hosted by `qmtcode` on Windows
- **THEN** the request fails with `terminal_unsupported`

### Requirement: Terminal configuration table
Single and quorum agent configurations SHALL accept a top-level `[terminal]` table. Unknown keys and invalid values SHALL fail configuration loading with an error naming the key. Changes SHALL take effect when `qmtcode` restarts.

#### Scenario: Defaults apply without a terminal table
- **WHEN** an agent configuration has no `[terminal]` table
- **THEN** terminals are enabled with the default shell, 4 per session, 32 in total, 10000 lines of scrollback and a 86400-second detached timeout

#### Scenario: Invalid terminal settings are rejected
- **WHEN** a configuration sets `terminal.max_per_session = 0`, `terminal.max_total` below `terminal.max_per_session`, `terminal.shell = []`, or an unknown key `terminal.colour`
- **THEN** loading fails with an error naming the offending key

### Requirement: Terminal enable and shell keys
The table SHALL accept:
- `terminal.enabled` (boolean, default `true`): whether this host serves terminals.
- `terminal.shell` (array of strings, default unset): program and arguments for new terminals. When set, it SHALL be nonempty and its first element a nonempty string.

#### Scenario: Enable and shell settings are accepted
- **WHEN** a configuration sets `terminal.enabled = true` and `terminal.shell = ["/bin/zsh", "-l"]`
- **THEN** it loads and new terminals run `/bin/zsh -l`

### Requirement: Terminal limit keys
The table SHALL accept:
- `terminal.max_per_session` (integer, default `4`, range 1 to 32);
- `terminal.max_total` (integer, default `32`, range 1 to 256, at least `max_per_session`);
- `terminal.scrollback_lines` (integer, default `10000`, range 0 to 100000);
- `terminal.detached_timeout_secs` (integer seconds, default `86400`, range 0 to 2592000; `0` disables the timeout).

#### Scenario: Limit settings are accepted
- **WHEN** a configuration sets `max_per_session = 1`, `max_total = 8`, `scrollback_lines = 0` and `detached_timeout_secs = 0` under `[terminal]`
- **THEN** it loads, and the host allows one terminal per session, eight in total, keeps no scrollback and never times out detached terminals
