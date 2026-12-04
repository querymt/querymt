# delegate-repository-knowledge Specification

## Purpose

Defines how the repository knowledge of a runtime reaches its delegates: which repository tool selectors a delegate may use and when they are rejected, which delegate sessions receive retrieval guidance, how automatic delivery and the session-start warm-up are decided per agent, and when excluded retrieval tools are reported.

## Requirements

### Requirement: Delegates can select the repository knowledge tools
`repo_knowledge_query`, `repo_knowledge_get`, `repo_knowledge_list` and `repo_knowledge_stats` SHALL be valid built-in selectors in the `tools` list of a `[[delegates]]` entry, of a local member added with `querymt/agents/add`, and of the `[planner]` of a `[quorum]` configuration. When repository knowledge is enabled for the runtime, a delegate SHALL be offered exactly the repository tools its `tools` list selects, and all four when its `tools` list is empty.

#### Scenario: Delegate with listed repository tools is offered them
- **WHEN** `[agent.repository_knowledge] enabled = true` and the `[[delegates]]` entry `explorer` lists `read_tool`, `repo_knowledge_query` and `repo_knowledge_get` in `tools`
- **THEN** the runtime builds
- **AND** a session of `explorer` is offered `repo_knowledge_query` and `repo_knowledge_get`
- **AND** it is offered neither `repo_knowledge_list` nor `repo_knowledge_stats`

#### Scenario: Delegate without listed repository tools is not offered them
- **WHEN** `[agent.repository_knowledge] enabled = true` and the entry `coder` lists only `read_tool` and `edit` in `tools`
- **THEN** a session of `coder` is offered none of the four repository tools

#### Scenario: Delegate answers a repository query from its own checkout
- **WHEN** repository knowledge is enabled, `explorer` lists `repo_knowledge_query`, and a session of `explorer` whose working directory is a checkout with a `.qmt/knowledge.toml` manifest calls `repo_knowledge_query`
- **THEN** the call succeeds with results cited from that checkout

#### Scenario: Quorum planner with listed repository tools loads
- **WHEN** a `[quorum]` configuration sets `[quorum.repository_knowledge] enabled = true` and its `[planner]` lists `repo_knowledge_query` in `tools`
- **THEN** the configuration loads and the runtime builds

### Requirement: Selecting repository tools requires the feature
When repository knowledge is not enabled, a delegate whose `tools` list selects a repository knowledge tool SHALL be rejected: loading the configuration SHALL fail, building a runtime with such a delegate SHALL fail, and `querymt/agents/add` SHALL fail and leave the roster unchanged. The error SHALL name the delegate, the tool and the `repository_knowledge` key `enabled`. The root agent's `tools` list SHALL NOT be subject to this rule.

#### Scenario: Delegate lists a repository tool while the feature is disabled
- **WHEN** a configuration has no `[agent.repository_knowledge]` table and its `[[delegates]]` entry `explorer` lists `repo_knowledge_query` in `tools`
- **THEN** loading fails with an error naming `explorer`, `repo_knowledge_query` and `[agent.repository_knowledge] enabled`

#### Scenario: Quorum delegate lists a repository tool while the feature is disabled
- **WHEN** a `[quorum]` configuration has `[quorum.repository_knowledge] enabled = false` and its delegate `explorer` lists `repo_knowledge_get` in `tools`
- **THEN** loading fails with an error naming `explorer`, `repo_knowledge_get` and `[quorum.repository_knowledge] enabled`

#### Scenario: Builder delegate lists a repository tool while the feature is disabled
- **WHEN** a runtime is built through the Rust builder without repository knowledge and with a delegate `explorer` whose tools contain `repo_knowledge_query`
- **THEN** the build fails with an error naming `explorer` and `repo_knowledge_query`

#### Scenario: Runtime-added member lists a repository tool while the feature is disabled
- **WHEN** a runtime without repository knowledge receives `querymt/agents/add` for a local member `scout` whose `tools` list contains `repo_knowledge_get`
- **THEN** the request fails with an error naming `scout`, `repo_knowledge_get` and `[agent.repository_knowledge] enabled`
- **AND** the roster and its generation are unchanged

#### Scenario: Root agent listing repository tools still loads while the feature is disabled
- **WHEN** `[agent] tools` lists the four repository tools and `[agent.repository_knowledge] enabled` is false or absent
- **THEN** the runtime builds
- **AND** a session of the root agent is offered none of the four repository tools

### Requirement: Retrieval guidance is decided per delegate
A new session of a delegate SHALL receive the repository retrieval guidance exactly when repository knowledge is enabled for the runtime and both `repo_knowledge_query` and `repo_knowledge_get` are usable under that delegate's own `tools` list. Whether the root agent can use the tools SHALL NOT matter.

#### Scenario: Delegate with retrieval tools receives guidance when the root does not
- **WHEN** repository knowledge is enabled, the root agent's `tools` list selects no repository tool, and `explorer` lists `repo_knowledge_query` and `repo_knowledge_get`
- **THEN** the stored system prompt of a new `explorer` session contains the retrieval guidance exactly once
- **AND** the stored system prompt of a new root session does not contain it

#### Scenario: Delegate without the fetch tool receives no guidance
- **WHEN** repository knowledge is enabled and `explorer` lists `repo_knowledge_query` but not `repo_knowledge_get`
- **THEN** the stored system prompt of a new `explorer` session does not contain the retrieval guidance

### Requirement: Excluded retrieval tools are reported per runtime
The configuration mismatch report for excluded retrieval tools SHALL be emitted only when no agent of the runtime, the root or a delegate, can use both `repo_knowledge_query` and `repo_knowledge_get`. An agent that does not select the tools, in a runtime where another agent can use them, SHALL receive no guidance and SHALL NOT be reported.

#### Scenario: Root without retrieval tools is not reported when a delegate has them
- **WHEN** repository knowledge is enabled, the root agent's `tools` list selects no repository tool, `explorer` lists `repo_knowledge_query` and `repo_knowledge_get`, and a root session is created
- **THEN** no warning about unusable retrieval tools is logged for that session

#### Scenario: Runtime where no agent has retrieval tools is reported
- **WHEN** repository knowledge is enabled, neither the root agent's nor any delegate's `tools` list selects `repo_knowledge_query` and `repo_knowledge_get`, and a root session is created
- **THEN** a warning that the retrieval tools are not usable is logged

### Requirement: Automatic delivery is decided per agent
Orientation, index enrichment and post-compaction re-delivery SHALL run for a session according to the effective delivery settings of that session's agent: the profile's delivery settings for the root agent, and for a delegate those settings with the delegate's own override applied. The per-turn delivery budget of the session SHALL use the same effective limits. The index, its root and its limits SHALL stay shared by all agents of the runtime.

#### Scenario: Orientation enabled for one delegate only
- **WHEN** repository knowledge is enabled with both profile delivery stages off, `explorer` sets `[delegates.repository_knowledge.delivery] orientation = true`, and a prompt that matches an indexed document is sent to an `explorer` session and to a root session
- **THEN** the first model request of the `explorer` session carries an orientation card for that document
- **AND** the first model request of the root session carries no repository card

#### Scenario: Delegate opts out of profile-wide delivery
- **WHEN** the profile sets `orientation = true` and `index_context = true`, `coder` sets `[delegates.repository_knowledge.delivery]` with `orientation = false` and `index_context = false`, and a `coder` session receives a matching prompt and then calls `index` on a file with associated knowledge
- **THEN** the `coder` session receives no repository card for the prompt and none after the `index` call
- **AND** a root session receives a card in both situations

#### Scenario: Delegate budget override limits its cards
- **WHEN** the profile sets `orientation = true` and `max_cards = 2`, `explorer` sets `[delegates.repository_knowledge.delivery] max_cards = 1`, and a prompt matches two indexed documents
- **THEN** an `explorer` session receives one orientation card for that prompt
- **AND** a root session receives two

### Requirement: Delivery overrides never enable the feature or grant tools
A delegate's delivery override SHALL have no effect while repository knowledge is not enabled for the runtime: the configuration SHALL load, no repository file SHALL be read for the delegate, and no card SHALL be delivered. An override SHALL NOT add a repository tool to a delegate's `tools` list.

#### Scenario: Delivery override without the feature has no effect
- **WHEN** `[agent.repository_knowledge] enabled` is false or absent, `explorer` selects no repository tool and sets `[delegates.repository_knowledge.delivery] orientation = true`, and an `explorer` session receives a prompt in a checkout with a knowledge manifest
- **THEN** the runtime builds and the session's first model request carries no repository card
- **AND** no knowledge index is created for the checkout

#### Scenario: Delivery override does not offer repository tools
- **WHEN** repository knowledge is enabled, `explorer` lists only `read_tool` in `tools` and sets `[delegates.repository_knowledge.delivery] orientation = true`
- **THEN** an `explorer` session is offered none of the four repository tools
- **AND** an orientation card it receives cites its source by relative path without instructing a `repo_knowledge_get` call

### Requirement: Session-start warm-up follows the agent's delivery settings
Creating a session SHALL start the background build of the checkout's knowledge index only when the session's agent has an automatic delivery stage enabled in its effective delivery settings and the checkout has a knowledge manifest.

#### Scenario: Delegate with orientation warms its checkout
- **WHEN** repository knowledge is enabled with both profile delivery stages off, `explorer` sets `[delegates.repository_knowledge.delivery] orientation = true`, and an `explorer` session is created in a checkout with a knowledge manifest
- **THEN** the background build of that checkout's index starts

#### Scenario: Delegate that opted out does not warm its checkout
- **WHEN** the profile sets `orientation = true`, `coder` sets `[delegates.repository_knowledge.delivery]` with `orientation = false` and `index_context = false`, and a `coder` session is created in a checkout with a knowledge manifest
- **THEN** no background build of that checkout's index is started by the session's creation

### Requirement: Runtime-added members accept delivery overrides
A local member added with `querymt/agents/add` SHALL accept `repository_knowledge.delivery` with the same keys, limits and validation as a `[[delegates]]` entry, and its sessions SHALL use the resulting effective delivery settings.

#### Scenario: Runtime-added member with a delivery override
- **WHEN** a runtime with repository knowledge enabled and both profile delivery stages off receives `querymt/agents/add` for a local member `scout` with `repository_knowledge.delivery.orientation = true`
- **THEN** the member is added
- **AND** a `scout` session that receives a prompt matching an indexed document carries an orientation card in its first model request

#### Scenario: Runtime-added member with an unknown delivery key is rejected
- **WHEN** `querymt/agents/add` describes a local member with `repository_knowledge.delivery.cards = 1`
- **THEN** the request fails with an error naming `cards`
- **AND** the roster and its generation are unchanged
