# Spec Delta

## Purpose

Defines how optional features (extensions) are composed into an agent runtime: how their presence is reported to clients, how their extension methods are routed, and in which order they start and stop.

## ADDED Requirements

### Requirement: The capabilities report lists what the runtime serves
`querymt/capabilities` SHALL derive `methods` and `notifications` from the features that are part of the runtime and from their current state, not from a fixed list. Every listed method SHALL be served. Every extension method a feature serves SHALL be listed, unless that feature reports it as unavailable in its current state. Method names and payload shapes that exist before this change SHALL be kept, except `querymt/chat` and `querymt/tokenCount`, which are removed.

#### Scenario: Worktree methods are listed
- **WHEN** a client reads `querymt/capabilities` from a runtime that manages worktrees
- **THEN** `methods` contains `querymt/worktree/create`, `querymt/worktree/list`, `querymt/worktree/status`, `querymt/worktree/result`, `querymt/worktree/publish`, `querymt/worktree/merge`, `querymt/worktree/handoff`, `querymt/worktree/remove`, `querymt/worktree/recover` and `querymt/worktree/archive`

#### Scenario: Runtime without worktree management
- **WHEN** a client reads `querymt/capabilities` from a runtime that does not manage worktrees
- **THEN** `methods` contains no `querymt/worktree/` method

#### Scenario: Plugin update method is listed
- **WHEN** a client reads `querymt/capabilities` from a runtime that can update provider plugins
- **THEN** `methods` contains `querymt/updatePlugins`

#### Scenario: Listed method is served
- **WHEN** a client calls any method named in `methods` with valid parameters
- **THEN** the answer is not method-not-found (`-32601`)

#### Scenario: Mesh access methods follow the access store
- **WHEN** a runtime that includes the mesh feature has no mesh access store, and a client reads `querymt/capabilities`
- **THEN** `methods` contains no mesh access method, `notifications` does not contain the peer-access-changed notification, and `mesh_access_version` is absent

#### Scenario: Notifications of an absent feature are not listed
- **WHEN** a client reads `querymt/capabilities` from a runtime built without the mesh feature
- **THEN** `notifications` contains no `querymt/mesh/` notification

#### Scenario: Report is otherwise unchanged
- **WHEN** a client reads `querymt/capabilities` before and after this change from runtimes with the same features and state
- **THEN** `querymt_control_version`, `agent`, `transport`, `features`, `mesh_access_version` and `elicitation_recovery` are equal
- **AND** `methods` and `notifications` differ only by the worktree methods, `querymt/updatePlugins` and the notifications of absent features

### Requirement: A method of an absent feature is not found
A call to an extension method whose feature is not part of the build, or to a name no feature serves, SHALL be answered with method-not-found (`-32601`), and no part of the request SHALL take effect. A method whose feature is part of the build but not usable in its current state SHALL keep the answer it gives before this change.

#### Scenario: Mesh method in a build without the mesh feature
- **WHEN** a client calls `querymt/mesh/status` on a runtime built without the mesh feature
- **THEN** the answer is method-not-found (`-32601`)

#### Scenario: Removed placeholder methods
- **WHEN** a client calls `querymt/chat` or `querymt/tokenCount`
- **THEN** the answer is method-not-found (`-32601`)

#### Scenario: Unknown method name
- **WHEN** a client calls `querymt/doesNotExist`
- **THEN** the answer is method-not-found (`-32601`)

#### Scenario: Mesh method while no mesh is running
- **WHEN** a client calls `querymt/mesh/nodes` on a runtime that includes the mesh feature and has no mesh running
- **THEN** the answer is the same as before this change

### Requirement: Two features cannot serve the same method
A runtime SHALL fail to start when two features register the same extension method or the same extension notification. The error SHALL name the method or notification and both features, and no client connection SHALL be accepted.

#### Scenario: Duplicate method registration
- **WHEN** a runtime is composed with two features that both register `querymt/schedules/list`
- **THEN** startup fails with an error naming `querymt/schedules/list` and both features

### Requirement: Features start in order and stop in reverse
A runtime SHALL start the background work of its features in the order in which they are composed, and on shutdown SHALL stop them in the reverse order. Shutdown SHALL stop every started feature even when one of them fails to stop, and SHALL stop each feature at most once.

#### Scenario: Shutdown order
- **WHEN** a runtime composed of features A, then B, then C shuts down
- **THEN** C is stopped first, then B, then A

#### Scenario: One feature fails to stop
- **WHEN** feature B returns an error while stopping
- **THEN** feature A is still stopped, and the error of B is logged at warning level

#### Scenario: Shutdown requested twice
- **WHEN** shutdown is requested a second time after it completed
- **THEN** no feature is stopped again

### Requirement: An aborted startup stops what it started
When runtime startup is aborted because a feature failed to start, the runtime SHALL stop the features it already started, in reverse order, before it reports the failure. The reported error SHALL name the feature that failed. Which start failures abort startup SHALL be the same as before this change.

#### Scenario: Startup aborted by the second feature
- **WHEN** features A, B and C are composed in that order and the start of B fails with an error that aborts startup
- **THEN** A is stopped, C is never started, and the startup error names B

#### Scenario: Scheduler lease held by another process
- **WHEN** the scheduler cannot acquire its lease at startup
- **THEN** the runtime starts, and the schedule methods answer as they do before this change

### Requirement: Composition does not change feature behaviour
A runtime composed of the same features and configuration as before this change SHALL behave the same in configuration loading, hooks, middleware decisions, tool calls, model selection, ACP session updates and persisted session state.

#### Scenario: Recipe picked as a session's model
- **WHEN** a client sets a session's model to a recipe that is downloaded, before and after this change
- **THEN** the session runs the same model files with the same options, and reports the same model id

#### Scenario: Recipe that cannot be used
- **WHEN** a client sets a session's model to a recipe that is not downloaded
- **THEN** the selection fails with the same error value as before this change, and the session's model is unchanged

#### Scenario: Configuration with every section
- **WHEN** a configuration file that uses `[agent]`, `[[mcp]]`, `[[middleware]]`, `[mesh]`, `[[remote_agents]]`, `[dotagents]` and `[[delegates]]` is loaded before and after this change
- **THEN** it loads to the same effective configuration, and an unknown key is rejected with the same error

#### Scenario: Recorded session replays to the same updates
- **WHEN** a stored session journal is replayed to ACP session updates before and after this change
- **THEN** the two update sequences are equal

#### Scenario: Mesh section in a build without the mesh feature
- **WHEN** a configuration with a `[mesh]` section is loaded by a runtime built without the mesh feature
- **THEN** loading and startup give the same result as before this change
