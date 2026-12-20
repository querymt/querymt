# Spec Delta

## ADDED Requirements

### Requirement: Event subscription does not wait for the session
A session owner SHALL answer a subscription to a session's live events, an unsubscription and an attachment check without waiting for other requests queued at that session. A successful subscription answer SHALL mean that live delivery to the subscriber is installed, not only that the request was received.

#### Scenario: Subscription while the session is busy
- **WHEN** a session is handling a request that takes two seconds, and a peer with session access subscribes to its events
- **THEN** the subscription is acknowledged before the two-second request finishes

#### Scenario: Event produced right after the acknowledgement
- **WHEN** a subscription is acknowledged and the session then produces an event
- **THEN** that event reaches the subscriber as a live update

#### Scenario: Attachment check while the session is busy
- **WHEN** a session is handling a request that takes two seconds, and an attaching agent checks its attachment
- **THEN** the check is answered before the two-second request finishes

#### Scenario: Subscriber without session access
- **WHEN** a peer whose grant does not include sessions subscribes to a session's events
- **THEN** the subscription is refused with an access-denied error and no live delivery is installed

### Requirement: A subscription names its relay directly
A subscription to a session's live events SHALL carry a direct reference to the subscriber's relay together with the relay's name. The owner SHALL NOT find a relay by looking its name up, and SHALL refuse a subscription whose relay reference does not belong to the requesting peer.

#### Scenario: Subscription with a relay reference
- **WHEN** an attaching agent subscribes with a reference to its relay and the relay's name
- **THEN** the owner installs live delivery to that relay

#### Scenario: Subscription with a name only
- **WHEN** a peer sends a subscription that carries a relay name and no relay reference
- **THEN** the owner refuses it and installs no live delivery

#### Scenario: Relay reference of another peer
- **WHEN** a peer subscribes with a relay reference that belongs to a different peer
- **THEN** the owner refuses the subscription with an access-denied error

### Requirement: Replacing a subscription loses no events
When a relay that already has live delivery for a session subscribes to it again, the owner SHALL install the new delivery before it ends the old one, so that every event the session produces after the first acknowledgement reaches the relay at least once.

#### Scenario: Same relay subscribes twice
- **WHEN** a relay subscribes to a session, the session produces events continuously, and the relay subscribes again
- **THEN** the relay receives every event produced after the first acknowledgement, with no gap in the session sequence

#### Scenario: Unsubscribe by name and reference
- **WHEN** two relays with the same sequence id from different peers are subscribed to one session, and one of them unsubscribes
- **THEN** only that relay's delivery ends
