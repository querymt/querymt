# Spec Delta

## ADDED Requirements

### Requirement: Members added at runtime cannot declare hooks
`querymt/agents/add` SHALL refuse a `local` member whose description sets `hooks`, because hooks run commands on the host and only a configuration the user chose may declare them. The request SHALL fail with an error stating that `hooks` is only supported for configured delegates and SHALL leave the roster and its generation unchanged.

#### Scenario: Hooks are not accepted for a member added at runtime
- **WHEN** a client adds a local member whose description sets `hooks`
- **THEN** the request fails with an error stating that `hooks` is only supported for configured delegates
- **AND** the roster and its generation are unchanged
