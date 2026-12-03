# Spec Delta

## ADDED Requirements

### Requirement: Unsequenced relay messages are delivered immediately
Relay messages without a sequence number, such as heartbeats and connection notices, SHALL be delivered immediately as received, and SHALL NOT release or reorder sequenced messages held for a gap.

#### Scenario: Heartbeat while sequenced messages are held
- **WHEN** a heartbeat arrives while sequenced messages are held for a gap
- **THEN** the heartbeat is handled immediately and does not release or reorder held data

#### Scenario: Connection notice before the first batch
- **WHEN** a connection notice without a sequence number arrives before the first sequenced batch of a request
- **THEN** it is delivered at once, and the batches that follow are delivered in host order

## REMOVED Requirements

### Requirement: Unsequenced and mixed-version relays keep current behaviour
**Reason**: All mesh nodes run the same build, so a host without sequencing or a client without ordered delivery no longer exists. The requirement's scenarios "Old host, new client" and "New host, old client" described those peers. A modified requirement cannot drop scenarios, so the part that still applies is restated as `Unsequenced relay messages are delivered immediately`.
**Migration**: Upgrade every mesh node together. A peer that does not support the sharing protocol is refused as described in `mesh-sharing-protocol`.
