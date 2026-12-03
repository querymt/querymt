## MODIFIED Requirements

### Requirement: Incomplete transfer is reported, not hidden

If an authorized load exceeds its transfer budget, the agent SHALL return a typed, retryable remote-transfer error, never partial history. If the owner is unreachable, the agent MAY serve a complete local copy marked stale unless a known denial applies. A confirmed denial SHALL return an access error, with neither transfer fallback nor cache fallback. This does not recall copies already delivered to the peer.

#### Scenario: Owner becomes unreachable mid-transfer
- **WHEN** the owner stops responding before the recent window has been transferred
- **THEN** the load fails with a retryable remote-transfer error rather than returning partial history

#### Scenario: Owner offline, window already local
- **WHEN** the owner is unreachable and the permitted window was transferred in full with no known denial since
- **THEN** a load served from the local copy is explicitly marked cached and possibly out of date

#### Scenario: Confirmed denial cannot fall back to cached history
- **WHEN** an owner refuses a session load after it was previously cached
- **THEN** the attaching agent returns an access error and does not satisfy the load from cache even if the owner subsequently goes offline
