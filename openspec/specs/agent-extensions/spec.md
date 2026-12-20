# agent-extensions Specification

## Purpose

Defines how optional features (extensions) are composed into an agent runtime: how their presence is reported to clients, how their extension methods are routed, and in which order they start and stop.

## Requirements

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

#### Scenario: Profile methods with profiles or a mesh
- **WHEN** a client reads `querymt/capabilities` from a runtime that has profiles, or that has a mesh running
- **THEN** `methods` contains `querymt/profiles` and the delegate-model methods, and `notifications` contains their change notification

#### Scenario: Profile methods without profiles and without a mesh
- **WHEN** a client reads `querymt/capabilities` from a runtime that has no profiles and no mesh running
- **THEN** `methods` contains neither `querymt/profiles` nor a delegate-model method

#### Scenario: Recovery method called outside a client connection
- **WHEN** an elicitation recovery method named in `methods` is called through the Rust API, without a client connection
- **THEN** the answer is the recovery-denied error that a connection without recovery support gets, not method-not-found (`-32601`)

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

### Requirement: Two features cannot fill the same single role
A runtime SHALL fail to start when two features both fill a role that only one feature can fill, such as deciding where a session lives. The error SHALL name the role and both features, and no client connection SHALL be accepted.

#### Scenario: Two features decide where sessions live
- **WHEN** a runtime is composed with two features that both decide where a session lives
- **THEN** startup fails with an error naming that role and both features

### Requirement: A runtime does not start without a feature it needs
When a composed feature requires a role that no composed feature fills, the runtime SHALL fail to start. The error SHALL name the missing role and the feature that requires it, and no client connection SHALL be accepted.

#### Scenario: Feature composed without the one it needs
- **WHEN** a runtime is composed with a feature that requires a role no composed feature fills
- **THEN** startup fails with an error naming the role and the requiring feature

### Requirement: Features start after what they depend on and stop in reverse
A runtime SHALL start the background work of a feature after that of every composed feature it depends on, and on shutdown SHALL stop features in the reverse of the order in which they were started. Shutdown SHALL stop every started feature even when one of them fails to stop, and SHALL stop each feature at most once. A feature that is still stopping at its deadline SHALL NOT delay the others, and shutdown as a whole SHALL return within its total time limit.

#### Scenario: Shutdown order
- **WHEN** a runtime composed of feature A, feature B that depends on A, and feature C that depends on B shuts down
- **THEN** C is stopped first, then B, then A

#### Scenario: Feature listed before the one it depends on
- **WHEN** a runtime is composed with feature B listed before feature A, and B depends on A
- **THEN** A is started before B, and B is stopped before A

#### Scenario: Features that depend on each other
- **WHEN** a runtime is composed with two features that each depend on the other
- **THEN** startup fails with an error naming both features

#### Scenario: One feature fails to stop
- **WHEN** feature B returns an error while stopping
- **THEN** feature A is still stopped, and the error of B is logged at warning level

#### Scenario: One feature does not stop in time
- **WHEN** feature B is still stopping at its deadline
- **THEN** feature A is stopped, and the overrun of B is logged at warning level

#### Scenario: Several features do not stop in time
- **WHEN** so many features are still stopping at their deadlines that the total time limit is reached
- **THEN** shutdown returns at the total time limit, and every started feature has been asked to stop

#### Scenario: Shutdown of a runtime with schedules, a mesh and delegation
- **WHEN** a runtime that runs schedules, has joined a mesh and has delegate agents shuts down
- **THEN** the scheduler stops first, then delegation and its delegate agents stop, then the mesh is left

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

### Requirement: Delegate and profile agents get the features of their runtime
A delegate agent SHALL run with its own configured skills, hooks and middleware and with its runtime's worktree management, repository knowledge, model recipes and mesh, as before this change. Each profile's runtime SHALL start and stop its own features. A request for a session SHALL be served by the runtime that owns the session, whichever profile or delegate that is, as before this change.

#### Scenario: Delegate with its own skills, hooks and middleware
- **WHEN** a task is delegated to an agent configured with its own skills, hooks and middleware, before and after this change
- **THEN** the delegate offers the same tools and runs the same hooks and middleware

#### Scenario: Delegate in a runtime that manages worktrees
- **WHEN** a task is delegated with isolation in a runtime that manages worktrees
- **THEN** the delegate runs in an isolated worktree, as before this change

#### Scenario: Delegate created after the mesh was joined
- **WHEN** a delegate agent is first used after its runtime joined a mesh
- **THEN** the delegate can use the mesh, as before this change

#### Scenario: Delegate whose model is a recipe
- **WHEN** a task is delegated to an agent whose configured model is a downloaded recipe, before and after this change
- **THEN** the delegate runs the same model files with the same options

#### Scenario: Second profile
- **WHEN** a second profile's runtime is created
- **THEN** it starts its own scheduler extension, which runs a scheduler when it holds its storage's lease (profiles over one storage share the first profile's scheduler, as before this change), and shutting it down stops only its own features

#### Scenario: Session of another profile on one connection
- **WHEN** a client calls a session method for a session that belongs to a profile other than the active one
- **THEN** the call is answered from that profile's runtime, with the same result as before this change

#### Scenario: Session of a delegate agent
- **WHEN** a client calls a session method for the session of a delegate agent
- **THEN** the call is answered from that delegate's runtime, with the same result as before this change

### Requirement: Composition does not change feature behaviour
A runtime composed of the same features and configuration as before this change SHALL behave the same in configuration loading, hooks, middleware decisions, tool calls, delegation waits, undo and redo, model selection, ACP session updates and persisted session state.

#### Scenario: Prompt blocked by a hook
- **WHEN** a prompt hook blocks a prompt in a runtime that also delivers repository knowledge
- **THEN** the prompt is refused with the hook's reason, and no repository knowledge is recorded as delivered for it

#### Scenario: Two delegations awaited in one turn
- **WHEN** an agent delegates two tasks in one turn and both finish, before and after this change
- **THEN** the agent is told the same outcomes in the same words

#### Scenario: Prompt after an undo
- **WHEN** a client undoes a turn and then sends a new prompt, before and after this change
- **THEN** the undone turn is removed from the session's history and plan before the new turn starts

#### Scenario: Undo on a session owned by another node
- **WHEN** an attaching agent with full access undoes and then redoes a turn of a session owned by another node, both on builds with this change
- **THEN** the owner restores the same files as before this change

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
