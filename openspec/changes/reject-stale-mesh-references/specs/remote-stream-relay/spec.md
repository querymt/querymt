# Spec Delta

## ADDED Requirements

### Requirement: A relay whose receiver no longer exists ends at once
When the receiving peer answers a relay message with "actor not running", or with any other failure stating that the message cannot be served by that receiver, the host SHALL stop relaying that stream, cancel the provider request behind it and release the stream, without waiting for the reconnect grace. Failures that leave the receiver's existence unknown, such as a timeout or a closed connection, SHALL keep the existing behaviour: the host retries until the reconnect grace expires.

#### Scenario: Client restarts mid-stream
- **WHEN** the receiving node restarts while a host relays a stream to it, reconnects, and answers the next relay message with "actor not running"
- **THEN** the host sends no further relay message for that stream
- **AND** the provider request behind the stream is cancelled

#### Scenario: Client briefly unreachable
- **WHEN** a relay message to the receiving node times out, and the node answers a later attempt within the reconnect grace
- **THEN** the host resumes the stream and the consumer receives every message in host order

#### Scenario: Client unreachable for the whole grace
- **WHEN** every relay attempt times out until the reconnect grace expires
- **THEN** the host ends the stream as it does today

### Requirement: Stream receivers are withdrawn when their session stops
A node SHALL withdraw the receivers it created for a session's provider streams when that session stops running on the node, for any reason. A relay message addressed to a withdrawn receiver SHALL be refused as "actor not running". A later stream for the same session SHALL get a new receiver. Receivers of other sessions, and receivers used by provider calls that belong to no session, SHALL be kept.

#### Scenario: Session stops after its streams ended
- **WHEN** a session whose provider streams have ended stops, and a relay message for its receiver then arrives
- **THEN** the node answers "actor not running"

#### Scenario: Session stops mid-stream
- **WHEN** a session stops while a host relays a provider stream to it
- **THEN** the node refuses the host's next relay message for that stream as "actor not running"
- **AND** the host sends no further relay message for that stream and cancels the provider request behind it

#### Scenario: Session loaded again after it stopped
- **WHEN** a session that stopped is loaded again and starts a provider stream on the same host
- **THEN** the stream is delivered in host order through a new receiver

#### Scenario: Another session keeps its stream
- **WHEN** one session stops while another session on the same node has a stream in progress from the same host
- **THEN** the other session's stream continues and is delivered in host order

#### Scenario: Provider call outside a session
- **WHEN** a session stops, and a provider call that belongs to no session then starts a stream from the same host
- **THEN** that stream is delivered in host order
