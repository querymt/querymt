## ADDED Requirements

### Requirement: Explicit model selection targets one node

`new`, `prompt --new`, and `set-model` SHALL accept `--node <label|peer-id|local>` separately from the model ID. Selecting a model without `--node` SHALL target `local`: the connected ACP server, not the CLI machine or the session owner. qmacp SHALL NOT infer the node from the model ID or discover a substitute based on model availability.

#### Scenario: Omitted node selects the ACP server
- **WHEN** a model ID containing `@` is advertised on both the connected server and a mesh peer and is selected without `--node`
- **THEN** the ID is passed intact and only the connected server is selected

### Requirement: Node selectors resolve deterministically

qmacp SHALL use the advertised mesh node list and the connected server identity when available. Reserve `local`, then match an exact peer ID, then a unique, case-sensitive label.

#### Scenario: Node labels and peer IDs resolve deterministically
- **WHEN** a user selects `<label>`, an exact `<peer-id>`, or `local`
- **THEN** qmacp resolves a unique label or exact ID, prefers an exact ID over a label, and treats `local` as reserved
- **AND** it rejects duplicate labels with candidate IDs and unknown selectors with a discovery hint, without writing a model binding

### Requirement: Node-only creation pins the profile model

On `new` or `prompt --new`, `--node` without `--model` SHALL pin the main model reported by the new session after profile selection. Without either flag, qmacp SHALL leave the profile route in effect.

#### Scenario: Node-only creation pins the profile model
- **WHEN** `new` or `prompt --new` receives `--node` without `--model`
- **THEN** qmacp reads the new session's main model and verifies that same model is pinned to the requested node
- **AND** if the model cannot be read or is not advertised on that node, qmacp fails without writing a route or sending a first prompt

#### Scenario: Creation without routing flags leaves the profile route alone
- **WHEN** `new` or `prompt --new` receives neither `--model` nor `--node`
- **THEN** qmacp leaves the profile's model routing in effect and does not write a main model binding

### Requirement: Existing-session prompts reject creation routing flags

`prompt` on an existing session SHALL accept `--cwd` for reopening the session. It SHALL reject the creation-only node and delegate flags, with or without `--cwd`.

#### Scenario: Existing-session prompt rejects creation routing flags
- **WHEN** `prompt` targets an existing session and receives a node or delegate flag for creation
- **THEN** qmacp rejects the flag without configuring or submitting a prompt

### Requirement: A pin requires a current exact advertisement

qmacp SHALL check the exact model ID in the selected node's available catalog. It SHALL reject a pin when the model is not advertised or the node is unavailable. A provider-wide entry is not an exact match. Cached entries SHALL NOT count for an unreachable node.

#### Scenario: Missing or unavailable model does not fall back
- **WHEN** only another node advertises the requested model, or the selected node goes offline while its advertisement is still cached
- **THEN** configuration fails with the requested model and node in the error, and qmacp neither selects another node nor sends a first prompt

#### Scenario: Provider-wide advertisement does not match a concrete model
- **WHEN** the selected node advertises only a provider-wide entry for the requested model's provider
- **THEN** qmacp rejects the pin as not advertised and does not send inference to test it

### Requirement: Pin preflight uses the existing catalog refresh

qmacp SHALL request `querymt/refreshModels` with `wait_for_completion: true` before pinning a model. For a peer, it SHALL require `available` in `meta.remote_node_availability`.

#### Scenario: Pin preflight uses a completed catalog refresh
- **WHEN** qmacp checks a peer pin
- **THEN** it requests the wait and checks the returned catalog and peer availability before writing

### Requirement: Configured routes respect the selected node

A server advertising `strict_model_routing_version: 1` SHALL accept `local` and peer IDs and preserve the physical node across forwarding. Re-selecting the current local model with no node, `local`, or the owner's ID SHALL be a no-op. Main-agent and delegate inference SHALL honor stored pins or fail. Mesh grants and quotas still apply. A receipt is not a grant, quota reservation, or proof of inference.

#### Scenario: A pinned route obeys mesh admission at execution
- **WHEN** a verified remote route becomes unavailable, loses its grant, or exhausts a quota before inference
- **THEN** execution reports the failure on the selected route without trying another node or changing grants or quotas

#### Scenario: Local delegate pin overrides inherited routing
- **WHEN** a delegate is pinned to the connected server and delegation routing selects a different provider node
- **THEN** the delegate uses the connected server as its provider node or reports an error on that route

#### Scenario: Forwarded writes preserve the selected physical node
- **WHEN** the connected ACP server forwards a pin to a different session owner
- **THEN** the stored route identifies the selected physical node, including when the caller selected `local`

### Requirement: Creation applies profile then explicit model settings

`new` and `prompt --new` SHALL select the profile at creation, then apply any main model and node pin before mode and effort. A pin overrides the profile route for single-agent and delegating profiles. If the mode changes, carry the same pair into that mode before setting effort. Do not reapply the profile. `prompt --new` SHALL verify all requested routes before submitting the first prompt.

#### Scenario: Explicit model survives profile and mode selection
- **WHEN** a user creates a session with a single-agent or delegating profile, an explicit model and node, and a mode that has a different saved binding
- **THEN** the profile is selected first and the requested model and node are set before the mode and effort
- **AND** the final active mode uses the expected model, selected node, and requested effort. The profile stays bound. No prompt is submitted before verification.

### Requirement: Main model pins require server readback

qmacp SHALL verify the `model` value and `_meta.querymt.modelEntry.node_id` through `session/resume` or `session/load` after setup. Fail if either is missing or differs from the expected model and selected node. An echo or event is not verification.

Expect the requested ID. For a cached file with a `default_recipe` in `querymt/models`, expect the recipe ID instead unless the file is the profile's own model. The receipt SHALL name the applied model or recipe.

#### Scenario: A cached file selects its default recipe
- **WHEN** a caller selects a cached file advertised with a `default_recipe`
- **THEN** qmacp verifies the recipe ID on the requested node and names it in the receipt
- **AND** for the profile's own model it verifies and reports the file ID instead
- **AND** any other readback fails verification

#### Scenario: An unverified or different pair fails
- **WHEN** the server readback omits the effective node or reports a different model or node
- **THEN** the explicit request fails with expected and available observed values, without substituting the requested values or submitting a first prompt

### Requirement: Main model output reports the observed node

Model-bearing `status`, `new`, `set-model`, `prompt --new`, and compact `inspect` status SHALL pair the model with `node`. Show the node ID, label if known, and whether it is local to the connected ACP server. On observation-only paths, an unknown route SHALL be reported as unknown, not local.

#### Scenario: Receipts agree with independent status
- **WHEN** `new` or `set-model` successfully selects a model on a peer and a separate invocation runs `status` or compact `inspect`
- **THEN** the main model and node agree without replaying a `provider_changed` event
- **AND** `prompt --new` reports the verified pair in its configured session output

### Requirement: Model inventory identifies each node

`models` SHALL retain separate entries for each node offering a model. Each entry SHALL include `node_id`, `node_label`, and `local`. Label the connected node `local` and use its peer ID, or null on a non-mesh server. For peers, use the discovery or catalog label, then the peer ID if neither is available. `models --usage` SHALL attach usage to the original entries before normalizing node IDs and labels.

#### Scenario: Inventory labels local and remote copies
- **WHEN** the same model is listed locally and by a peer with no label
- **THEN** `models` shows both copies, with the local marker for one and the peer ID as the label for the other
- **AND** `--usage` uses the local account for the local copy and the peer's account and quotas for the remote copy

### Requirement: Model inventory can be filtered by node

`models --node` SHALL use the same selector rules as model writes and combine with query, provider, and refresh options. Without `--node`, include all visible nodes.

#### Scenario: Inventory lists labeled copies and combines filters
- **WHEN** the same model is advertised locally and by `<label>` and `models` is run with and without `--node`
- **THEN** the unfiltered list shows both labeled copies, including the local marker
- **AND** the node filter selects exactly one node's entries and still respects the other filters

### Requirement: Delegate assignments are inspectable by session

`qmacp delegates <session>` SHALL list the bound profile's delegates through `querymt/session/delegateModels`. For each delegate show its ID, configured default model, nullable model and node override, reasoning effort, and source. Distinguish parent effort inheritance from explicit `auto`. Show the session revision, durability, and editability. Keep orphaned overrides separate from active delegates. Do not consult or change the profile runtime roster through `querymt/agents/*`.

#### Scenario: Delegate listing distinguishes defaults from overrides
- **WHEN** one delegate uses its profile default and another has a model and node override and explicit `auto` effort
- **THEN** the listing distinguishes both sources and efforts and reports revision, durability, and editability without changing any assignments

### Requirement: A delegate model write selects one route

`qmacp set-delegate-model <session> <agent> <model> [--node NODE] [--effort EFFORT]` SHALL target one current delegate. Omitted `--node` selects `local`. Omitted `--effort` preserves effort. Accepted effort values are `inherit`, `auto`, `low`, `medium`, `high`, and `max`.

#### Scenario: Delegate model selection defaults to local
- **WHEN** a caller sets a delegate model without a node or effort option
- **THEN** qmacp pins the model to the connected ACP server and preserves the delegate's effort

### Requirement: Reset restores the profile model and inherited effort

`qmacp set-delegate-model <session> <agent> --reset` SHALL remove the model, node, and effort overrides in one write. It SHALL send `modelId: null` and `reasoningEffort: null` without `nodeId`. It SHALL reject a model, node, or effort argument.

#### Scenario: Delegate update and reset verify persistent state
- **WHEN** a delegate is updated and then reset with separate invocations
- **THEN** each write uses the revision read by that invocation and verifies state by reading again
- **AND** update confirms model, node, and effort while reset confirms the profile model, no pin, and inherited parent effort

### Requirement: Standalone delegate effort writes preserve the route

`qmacp set-delegate-model <session> <agent> --effort EFFORT` SHALL change only effort. It SHALL reject `--node` and skip catalog checks. With strict routing v1, `querymt/session/setDelegateModel` SHALL accept omitted `modelId` with `reasoningEffort`, `expectedRevision`, and no `nodeId`. It SHALL preserve the stored model and node without validating or pinning the route.

#### Scenario: A standalone effort update leaves the delegate route unchanged
- **WHEN** `set-delegate-model <session> <agent> --effort EFFORT` targets a delegate with a remote override that is no longer advertised or a delegate without a model override
- **THEN** the revision-checked write succeeds without checking a model catalog and readback confirms the effort and the unchanged model and node override

### Requirement: Delegate writes are revision checked and verified

qmacp SHALL read an editable, durable snapshot before writing. It SHALL reject unknown delegates and write through `querymt/session/setDelegateModel` with the snapshot's `expectedRevision`. It SHALL read `querymt/session/delegateModels` again to verify model, node, effort, and the revision returned by the write. A notification is not readback. qmacp SHALL NOT retry conflicts or uncertain writes automatically.

#### Scenario: Delegate write needs an editable revision
- **WHEN** the delegate is unknown, the session is not editable, or the store lacks a durable revision
- **THEN** qmacp fails without sending a write

#### Scenario: Conflicting or uncertain delegate write is not retried
- **WHEN** a delegate write conflicts, loses its reply, or cannot be verified against the subsequent read
- **THEN** qmacp returns nonzero with the session, delegate, and known revision context, distinguishes rejection from an unconfirmed write, and sends no automatic follow-up write

### Requirement: Creation expands delegate flags by field

`new` and `prompt --new` SHALL accept repeatable `--delegate-model AGENT=MODEL`, `--delegate-node AGENT=NODE`, and `--delegate-effort AGENT=EFFORT`. `*` matches current delegates of the bound profile, not the main agent or orphan overrides. Named values override wildcard values for the same field. Reject duplicate field and selector pairs, unknown agents, and `*` when there are no delegates.

#### Scenario: Explicit delegate fields override wildcard fields
- **WHEN** a command supplies wildcard values and a per-agent node or model value
- **THEN** the per-agent value wins for that field only, and any delegate with a model assignment but no node assignment is pinned to the connected server rather than the main agent's node

### Requirement: Creation pins only delegates with model or node assignments

After expansion, a node-only entry SHALL pin the delegate's current override model or configured default. A model entry without a node SHALL pin to `local`, not to the main agent's node. An effort-only entry SHALL change only effort, without a route lookup or any change to the model or pin.

#### Scenario: Wildcard node keeps each delegate model
- **WHEN** `--delegate-node '*=<label>'` targets two delegates with different configured models and one has a per-agent effort setting
- **THEN** both models remain distinct and are pinned to `<label>`, effort is applied to the named delegate, and the first prompt follows verified readback of both writes

#### Scenario: Creation effort alone leaves delegate routes unchanged
- **WHEN** `new` or `prompt --new` supplies named or wildcard effort values and some targeted delegates receive no model or node assignment
- **THEN** effort changes for those delegates without changing or pinning their model or node, even in a batch that pins other delegates
- **AND** `prompt --new` waits for verification before submitting the first prompt

### Requirement: Creation checks the full delegate batch before writing

qmacp SHALL resolve and check every new delegate pin before any delegate write. If a route is unavailable, report the delegate ID, model, and node. Do not select another node or submit a prompt on validation failure.

#### Scenario: Invalid delegate batch cannot submit a prompt
- **WHEN** a delegate ID is unknown, assignments repeat a field and selector, or the selected node lacks one delegate's model
- **THEN** the error identifies the failed input, no delegate writes are sent, and no first prompt is submitted

### Requirement: Delegate batches stop and report partial results

qmacp SHALL apply and verify delegate writes in ID order using successive revisions. On failure, report confirmed assignments and any uncertain write. Do not submit the prompt, retry the write, or roll back earlier writes automatically.

#### Scenario: Partial delegate batch preserves recovery information
- **WHEN** a later delegate write is rejected or has an uncertain outcome after earlier writes were verified
- **THEN** qmacp returns the created session ID, confirmed delegates, and failed write context, and does not submit a prompt or roll back the verified writes

### Requirement: Routing commands preserve the qmacp CLI contract

Commands SHALL use the existing JSON or NDJSON envelopes on stdout and the existing exit classes. Success requires verified configuration when an explicit change is requested. Errors SHALL preserve known recovery IDs and distinguish setup failure from prompt submission. Read-only commands SHALL use available existing methods. If an explicit operation requires an unadvertised method or strict routing support, qmacp SHALL fail clearly before mutation rather than downgrade.

#### Scenario: Older servers do not get unverified writes
- **WHEN** a server lacks a required delegate method, strict route support, or mesh discovery for a peer selector
- **THEN** the affected operation fails with an unsupported-capability error before mutation
- **AND** model and status reads still use supported methods and show unknown rather than invented route metadata

#### Scenario: Configuration failure retains the created session ID
- **WHEN** verification fails or times out after a session is created
- **THEN** stdout contains a JSON error with the existing exit class and recovery session ID, `creationState: created`, and `deliveryState: not_submitted`
- **AND** `prompt --new` does not emit a successful `done` record or send a prompt

### Requirement: qmacp docs describe explicit and verified routing

The qmacp docs and `skills/qmacp/*.md` SHALL document the selectors, flags and commands; node-only creation; effort-only delegate updates and `--reset`; profile and delegate ordering; readback and no fallback; wildcard precedence; and error recovery. Examples SHALL distinguish a verified binding from successful inference.

#### Scenario: Documentation covers the new routing workflow
- **WHEN** a reader follows the docs or skill to create a profile session with a remote delegate and inspect it
- **THEN** the documented commands use the new options and explain verification, local defaults, intentional mixed nodes, and recovery without a blind retry
