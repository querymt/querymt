# Spec Delta

## ADDED Requirements

### Requirement: Native tools follow ordinary execution policy
QueryMT SHALL run native tools through normal argument validation, scheduling, hooks, middleware and server-qualified permission checks. Only the session's authorized interaction path can resolve user decisions. Provider assertions, tool annotations, a missing controller or failed delivery SHALL NOT grant approval. A permitted call sends `tools/call` with the original MCP name and approved object arguments to its bound provider.

#### Scenario: Permission belongs to the session
- **WHEN** a provider other than the controller serves an ask-required tool and attempts to answer the controller's permission request
- **THEN** the attempt cannot authorize a call, refusal or timeout sends nothing to the provider, and only a valid grant for a fresh call sends its approved arguments once

### Requirement: Native catalogs can require fresh approval
On native MCP connections QueryMT SHALL advertise `nativeMcpToolApproval: true` in `_querymt/capabilities`. For native tools only, `tools/list` `_meta["querymt/toolApproval"]: "everyCall"` SHALL require fresh user approval before dispatch, give no session grant, and never override a refusal or block. QueryMT SHALL ignore other values and discard other tool metadata. A changed marker on refresh SHALL invalidate grants for that binding. Approval wait SHALL NOT consume the native deadline.

#### Scenario: Native catalog requires approval on every call
- **WHEN** a provider marks one tool and leaves a sibling unmarked
- **THEN** each valid marked call requests approval with the complete arguments, no session option and no dispatch before consent or after refusal; consent after 60 seconds can still start a call, and the unmarked sibling follows ordinary approval policy

### Requirement: Native outcomes use normal tool reporting
QueryMT SHALL preserve ordered content, in-band errors and valid image data with MIME types through the normal tool result path; render non-null structured-only results as JSON text without duplicating blocks; and fail explicitly on invalid media or unsupported results. Only matching active progress SHALL feed transient throttled updates. Reports SHALL distinguish timeout, overload and inner MCP errors without exposing transport details or private payloads.

#### Scenario: Mixed media and structured output
- **WHEN** one call returns text and a valid PNG plus structured data and another returns only structured data
- **THEN** the first yields the text and typed image in order without duplicate JSON and the second yields JSON text; invalid base64 cannot become a successful empty image

#### Scenario: Native execution failure after progress
- **WHEN** progress reaches 3 of 10 with message `reading` and the complete tool result contains `isError: true` and text `unavailable`
- **THEN** the client sees `reading (30%)` in progress followed by one failed terminal update and the model receives the error content; replay contains no progress

#### Scenario: Native failures report only safe diagnostics
- **WHEN** a native call reaches its 60-second deadline, is refused for overload, returns an inner MCP error, or fails at the transport layer
- **THEN** the user and model see respectively that waiting stopped and the action may still be running, that the provider is overloaded, the inner code with bounded provider-labelled text, or a generic failure; error data, carrier metadata and request state are not reported

### Requirement: Native input cannot initiate more work
On `input_required`, QueryMT SHALL NOT request user input, initiate or offer a retry, persist or echo `requestState`, or send `inputResponses`. This restriction applies even without `inputRequests`. Existing ACP approvals and elicitation SHALL remain independent.

#### Scenario: Native input has no continuation
- **WHEN** a native call returns `resultType: "input_required"` with input requests or only opaque state
- **THEN** the call fails exactly once stating that additional input is not supported, with no prompt, retry control, state disclosure or further call even after a late message

#### Scenario: Unrelated interactions survive input rejection
- **WHEN** that rejection overlaps an ordinary ACP approval, an independent elicitation and a peer task requiring input
- **THEN** the original interaction owner still resolves each ordinary interaction once and the peer task still fails and receives its cancellation request

## MODIFIED Requirements

### Requirement: Cancelling a run cancels in-flight MCP tool calls on the server
When a run is cancelled while an MCP tool call is in flight, the system SHALL signal cancellation by the applicable transport and SHALL produce exactly one error result for that tool call without waiting for the server to respond. Native MCP-over-ACP SHALL target the outstanding hop-local outer ACP request with `$/cancel_request`, not a logical ID or an inner notification. Cancellation is best effort, not rollback.

#### Scenario: User cancels during a slow MCP tool
- **WHEN** the user cancels a run while an MCP stdio tool call has not yet returned
- **THEN** the MCP server receives `notifications/cancelled` for that request
- **AND** the tool call ends with a single error result whose text contains "Cancelled by user"
- **AND** no progress update for that tool call is published afterwards

#### Scenario: Native cancellation races completion
- **WHEN** the user cancels a run with an active native call before completion wins
- **THEN** QueryMT sends `$/cancel_request` with `params.requestId` equal to the outer ID, terminates the tool once with `Cancelled by user`, and ignores subsequent progress, `-32800` or a late success without cancelling another run's request

#### Scenario: No live request to cancel
- **WHEN** cancellation wins before dispatch or completion wins before cancellation
- **THEN** no unsent or completed request is cancelled or later started and the winning terminal outcome is not overwritten
