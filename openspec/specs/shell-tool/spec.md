# shell-tool Specification

## Purpose

Defines how the built-in `shell` tool bounds a command's running time, reports that it is still running, and shortens a long result for the model.

## Requirements

### Requirement: A running command reports progress
While a command runs, the `shell` tool SHALL emit a transient `tool_call_progress` event for its call every 10 seconds, whether or not the command prints anything. The event SHALL carry the elapsed time and the amount of output read so far. It SHALL NOT be stored and SHALL NOT reach any model. No event SHALL follow the call's `tool_call_end`.

#### Scenario: Quiet command reports progress
- **WHEN** a command prints nothing for 35 seconds
- **THEN** the call emits progress events at about 10, 20 and 30 seconds

#### Scenario: Fast command reports nothing
- **WHEN** a command ends within 10 seconds
- **THEN** the call emits no progress event

#### Scenario: Progress keeps a delegate from being judged stalled
- **WHEN** a delegate's `shell` call runs a command that prints nothing for longer than `wait_timeout_secs`
- **THEN** the delegation is not cancelled by the watchdog

### Requirement: A command is bounded by a timeout
The `shell` tool SHALL accept an optional `timeout_secs` argument, an integer of at least 1, default 1800. A command still running after that time SHALL be killed together with the processes it started. The call SHALL then return an ordinary, non-error result with the output read so far, `exit_code` -1, `"timed_out": true` and a `note` stating the limit and that the output is partial. A value that is not an integer of at least 1 SHALL be rejected as an invalid request naming `timeout_secs`.

#### Scenario: Command past its timeout
- **WHEN** a command prints `partial` and then runs for 60 seconds with `timeout_secs = 1`
- **THEN** the call returns after about one second with `stdout` `partial`, `timed_out` true and the command and its children no longer running

#### Scenario: Command within its timeout
- **WHEN** a command ends before its timeout
- **THEN** the result has no `timed_out` and no `note`

#### Scenario: Invalid timeout
- **WHEN** `timeout_secs` is 0, negative, fractional or a string
- **THEN** the call is rejected and the error names `timeout_secs`

### Requirement: A long result keeps its end
When a `shell` result exceeds the agent's `max_lines` or `max_bytes`, the result sent to the model SHALL keep the `exit_code` and the last lines and bytes of `stdout` and `stderr`, as valid JSON. Each shortened stream SHALL begin with a line stating how many earlier lines and bytes were omitted. The two streams SHALL share the limits: a stream that fits in half of a limit keeps all of it and leaves the rest to the other. The truncation notice SHALL say that the last lines are shown. The complete output SHALL be saved to the overflow file as plain text with `exit_code`, `stdout` and `stderr` as separate sections, so that each output line is one line of the file.

A result within the limits SHALL be returned unchanged. The byte limit SHALL apply to the result as the model receives it: the serialized envelope, escapes and omission lines included. The shares SHALL be decided from each stream's serialized size. Cutting by bytes SHALL end on a character boundary and SHALL keep as many bytes as the stream's share allows.

#### Scenario: Long build log
- **WHEN** a command prints 5000 lines to stdout and one line to stderr, and exits with status 3
- **THEN** the result has `exit_code` 3, the whole of stderr and the last lines of stdout, ending with line 5000
- **AND** `stdout` begins with a line stating how many earlier lines were omitted
- **AND** the overflow file starts with `exit_code: 3` and contains stdout line 1

#### Scenario: Both streams are long
- **WHEN** stdout and stderr each exceed the byte limit
- **THEN** each keeps about half of it

#### Scenario: Short output is unchanged
- **WHEN** the output is within `max_lines` and `max_bytes`
- **THEN** the result is exactly what the command produced, with no notice

#### Scenario: Multi-byte output
- **WHEN** stdout is made of two-byte characters and exceeds the byte limit
- **THEN** the kept text is whole characters and no longer than the limit
