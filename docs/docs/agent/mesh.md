# QueryMT Agent - Mesh Networking

Mesh networking enables QueryMT Agent to collaborate across multiple machines, allowing sessions to be shared, delegates to run remotely, and LLM calls to be routed to specific nodes.

## Overview

Mesh networking uses the **kameo** actor framework with **libp2p** for peer-to-peer communication. This enables:

- **Cross-machine sessions**: Share sessions across multiple machines
- **Remote agents**: Access agents running on other machines
- **Distributed computation**: Run heavy tasks on specialized hardware
- **Load balancing**: Distribute work across multiple nodes

## Architecture

```mermaid
flowchart LR
    subgraph A["Machine A"]
        AS[Agent Session]
        AG[GPU Worker]
    end
    subgraph B["Machine B"]
        BS[Agent Session]
        BL[LLM Provider]
    end

    AS <-->|"Internet<br/>(libp2p Mesh)"| BS
```

## Quick Start

### High-Level API

```rust
use querymt_agent::prelude::*;

let agent = Agent::builder()
    .provider("anthropic", "claude-sonnet-4-5-20250929")
    .cwd(".")
    .tools(["read_tool", "shell", "edit"])
    .mesh(Mesh::hybrid())
    .build()
    .await?;

// Join an iroh mesh later without creating a second swarm.
agent.mesh().unwrap().join(invite_code).await?;
```

`Mesh::hybrid()` is the recommended default for API users. It starts one process-shared runtime with LAN discovery plus iroh transport enabled, so invites can be joined later on the same runtime.

### Starting a Mesh Node

```bash
# Start mesh node (default: /ip4/0.0.0.0/tcp/9000)
cargo run --example qmtcode --features remote -- --mesh

# Start on custom port
cargo run --example qmtcode --features remote -- --mesh=/ip4/0.0.0.0/tcp/9001

# Start with dashboard and mesh
cargo run --example qmtcode --features "dashboard remote" -- --dashboard --mesh
```

### Connecting to a Mesh

```bash
# Connect to specific peer
cargo run --example qmtcode --features remote -- --mesh=/ip4/192.168.1.100/tcp/9000
```

## Configuration

### Basic Mesh Configuration

```toml
[mesh]
enabled = true
listen = "/ip4/0.0.0.0/tcp/9000"  # Multiaddr to listen on
transport = "iroh"                 # Enable iroh transport for invite joins
discovery = "mdns"                 # "mdns" | "kademlia" | "none"
auto_fallback = false              # Allow mesh provider discovery
node_name = "my-agent-node"        # Optional: human-readable name
identity_file = "~/.qmt/mesh_identity.key"  # Optional: identity keypair

[mesh.lan]
enabled = true

# Explicit peers to connect to
[[mesh.peers]]
name = "dev-gpu"
addr = "/ip4/192.168.1.100/tcp/9000"

# Request timeout for non-streaming calls
request_timeout_secs = 300

# Grace period for stream reconnection
stream_reconnect_grace_secs = 120
```

This is the config equivalent of `Mesh::hybrid()`: LAN stays enabled, and iroh transport is available for ad-hoc invite joins.

### Configuration Reference

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `enabled` | bool | `false` | Enable mesh networking |
| `listen` | string | `/ip4/0.0.0.0/tcp/0` | Multiaddr to listen on |
| `transport` | string | `"lan"` | Transport layer: `"lan"` or `"iroh"` |
| `iroh_gso` | bool | `true` | Enable UDP Generic Segmentation Offload on the shared iroh actor endpoint |
| `discovery` | string | `"mdns"` | Peer discovery method |
| `auto_fallback` | bool | `false` | Allow mesh provider discovery fallback |
| `node_name` | string | OS hostname | Human-readable node name advertised to peers |
| `identity_file` | string | `~/.qmt/mesh_identity.key` | Path to ed25519 identity keypair |
| `request_timeout_secs` | u64 | `300` | Timeout for non-streaming requests (seconds). It is also how long a request may wait while the node serving a model loads it (see [Loading a model on a remote node](#loading-a-model-on-a-remote-node)) |
| `stream_reconnect_grace_secs` | u64 | `120` | Grace period for stream reconnection (seconds) |
| `invite` | string | - | Invite token to join existing mesh (supports `${VAR}` interpolation) |

### Transport Modes

QueryMT supports two transport modes optimized for different network environments:

#### LAN Transport (Default)

Traditional TCP + QUIC transport optimized for local area networks:

```toml
[mesh]
enabled = true
transport = "lan"
```

**Characteristics:**
- ✅ **Fast**: Optimized for low-latency LAN connections
- ✅ **Zero-config discovery**: Automatic peer discovery via mDNS
- ✅ **Low overhead**: Direct TCP/QUIC connections
- ❌ **LAN only**: Cannot traverse NAT or connect over internet
- ❌ **Subnet limitations**: mDNS may not work across different subnets

**Use cases:**
- Development environments on local network
- Office networks with multiple machines
- High-bandwidth, low-latency requirements

#### Iroh Transport

Internet-capable transport with NAT traversal using the iroh networking library:

```toml
[mesh]
enabled = true
transport = "iroh"
```

GSO batches outgoing UDP packets to reduce CPU overhead and is enabled by
default. On systems with problematic UDP offload paths, opt out explicitly:

```toml
[mesh]
iroh_gso = false
```

This is a compatibility workaround, not a universal reliability guarantee. The
setting applies to the shared actor endpoint across all `[[mesh.iroh]]` scopes,
including mixed LAN+iroh runtimes and invite joins/reconnects. It does not change
LAN transport, encryption, authentication, or separately created payload endpoints.
The endpoint reads this setting at startup; restart to change it. `qmtcode` also
honors it from an explicit TOML config file or the profile selected by `--profile`.
Override it for this process without editing a profile:

```sh
qmtcode --profile default --mesh --mesh-iroh-gso=false
QMT_MESH_IROH_GSO=false qmtcode --profile default --mesh
qmtcode --mesh-join="$INVITE_TOKEN" --mesh-iroh-gso=false
```

Precedence: `--mesh-iroh-gso` > `QMT_MESH_IROH_GSO` > config/profile
`[mesh].iroh_gso` > default `true`. CLI and environment values must be `true` or
`false`; invalid values are rejected. An explicit `--mesh-iroh-gso=true` overrides
an environment value of `false`. The resolved value is applied before endpoint
bind for hosting, joining, and reconnecting, and stays fixed across profile
switches/reloads until the process restarts. These overrides require a build with
the `remote` feature; they do not enable mesh networking by themselves.

Rust callers set `MeshRuntimeConfig::iroh_gso`. Existing exhaustive runtime-config
struct literals must add `iroh_gso: true` to preserve previous behavior.

**Characteristics:**
- ✅ **Internet-capable**: Works across the internet
- ✅ **NAT traversal**: Automatic hole punching and relay fallback
- ✅ **Encrypted**: Built-in encryption and authentication
- ✅ **Relay network**: Falls back to relay servers when direct connection fails
- ❌ **Higher latency**: Slightly higher overhead than direct LAN
- ❌ **Requires invite**: Typically uses invite tokens for secure joining

**Use cases:**
- Remote team collaboration
- Distributed nodes across different networks
- Nodes behind NAT or firewalls
- Cloud + on-premises hybrid setups

#### Iroh DNS Policy

Iroh 1.3 uses system DNS with deferred public fallback by default. The N0 preset
also resolves endpoint addresses through HTTPS pkarr alongside DNS, improving
endpoint-ID-only dialing without changing reliable actor/provider streams.

Override DNS policy for the shared iroh endpoint, including hybrid runtimes:

```toml
[mesh]
enabled = true
transport = "iroh"

[mesh.iroh_dns]
system_defaults = true
fallback = "never"

# Optional additional primary resolver; replace with your actual DNS server.
[[mesh.iroh_dns.nameservers]]
addr = "192.0.2.53:443"
protocol = "https"
tls_server_name = "dns.internal"
```

Fallback modes are `deferred` (query fallback after primary failures), `eager`
(race primary and fallback), `if_system_empty` (fallback only when no system
nameservers are available), and `never`. Without system defaults, `if_system_empty`
behaves like eager fallback, following upstream semantics. Nameserver protocols
are `udp`, `tcp`, `tls`, and `https`; encrypted protocols optionally accept
`tls_server_name`. To replace public fallback resolvers, configure
`[[mesh.iroh_dns.fallback_nameservers]]` using the same nameserver fields.

Omitting `iroh_dns` preserves upstream defaults. Public fallback can disclose
queries or bypass corporate DNS policy; use explicit policy where required.
Disabling DNS fallback does **not** disable N0's public pkarr publisher/resolver
or relays and is not a private-network mode.

Settings apply at endpoint startup across all Iroh scopes. `qmtcode` preserves
the startup config/profile DNS policy for hosting, invite joins, reconnects, and
profile switches; restart to change it. Rust callers set
`MeshRuntimeConfig::iroh_dns` (`None` preserves defaults), or use
`join_mesh_via_invite_with_dns` for ad-hoc invite joins. Exhaustive runtime-config
struct literals must add `iroh_dns: None` to preserve existing behavior.

#### Comparison Table

| Feature | LAN Transport | Iroh Transport |
|---------|--------------|----------------|
| **Network** | Local network only | Internet-wide |
| **Discovery** | mDNS (automatic) | Invite tokens |
| **NAT Traversal** | No | Yes (hole punching + relay) |
| **Latency** | Very low | Low-medium |
| **Setup Complexity** | Minimal | Requires invite workflow |
| **Security** | Network-level | Built-in encryption |
| **Best For** | Development, LAN | Production, remote teams |

### Discovery Methods

#### mDNS (Default)

Automatic discovery on local network:

```toml
[mesh]
discovery = "mdns"
```

- **Pros**: Zero-config, automatic
- **Cons**: Local network only, may miss peers on different subnets

#### Kademlia DHT

Distributed discovery across the internet:

```toml
[mesh]
discovery = "kademlia"
```

- **Pros**: Cross-subnet, internet-wide
- **Cons**: Requires bootstrap nodes, more complex

#### Manual Peers

Explicit peer connections:

```toml
[mesh]
discovery = "none"

[[mesh.peers]]
name = "server1"
addr = "/ip4/192.168.1.100/tcp/9000"

[[mesh.peers]]
name = "server2"
addr = "/ip4/192.168.1.101/tcp/9000"
```

- **Pros**: Precise control, reliable
- **Cons**: Manual configuration required

#### Iroh Relay Discovery

Automatic discovery via iroh relay network (used with iroh transport):

```toml
[mesh]
transport = "iroh"
# Discovery is automatic via invite tokens and relay network
```

**How it works:**
1. Host creates invite token with embedded PeerId
2. Joiner connects to inviter via iroh relay
3. Relay network handles NAT traversal
4. Direct connection established when possible (hole punching)
5. Falls back to relay if direct connection fails

**Pros:**
- Works across the internet
- Automatic NAT traversal
- No manual peer configuration needed
- Encrypted by default

**Cons:**
- Requires invite token workflow
- Slightly higher latency than LAN
- Depends on iroh relay network availability

### Discovery Method Selection Guide

| Scenario | Recommended Method | Reason |
|----------|-------------------|--------|
| Development on local LAN | `mdns` + `lan` transport | Zero-config, automatic |
| Office network, multiple subnets | `kademlia` + `lan` transport | Cross-subnet discovery |
| Remote team, internet nodes | Invite tokens + `iroh` transport | NAT traversal, secure |
| Production, fixed infrastructure | `none` + explicit peers | Predictable, reliable |
| Mixed environment | Multi-transport (see below) | Best of both worlds |

## Multi-Transport Setup

QueryMT supports running multiple transports simultaneously, enabling nodes to participate in both LAN and internet meshes at the same time.

### Multi-Transport Architecture

```mermaid
flowchart TB
    subgraph Node["Mesh Node"]
        direction TB
        LAN["LAN Transport<br/>(mDNS discovery)"]
        Iroh1["Iroh Scope: 'personal'<br/>(Invite-based)"]
        Iroh2["Iroh Scope: 'team'<br/>(Invite-based)"]
    end
    
    LAN <--> Peers1["LAN Peers"]
    Iroh1 <--> Peers2["Internet Peers<br/>(personal mesh)"]
    Iroh2 <--> Peers3["Internet Peers<br/>(team mesh)"]
```

### Basic Multi-Transport Configuration

```toml
[mesh]
enabled = true

# LAN transport configuration
[mesh.lan]
enabled = true
listen = "/ip4/0.0.0.0/tcp/0"
discovery = "mdns"

# Iroh scope 1: Personal mesh
[[mesh.iroh]]
enabled = true
name = "personal"
invite = "${QMT_PERSONAL_INVITE}"

# Iroh scope 2: Team mesh
[[mesh.iroh]]
enabled = true
name = "team"
invite = "${QMT_TEAM_INVITE}"
```

### Configuration Reference

#### LAN Subtable (`[mesh.lan]`)

```toml
[mesh.lan]
enabled = true                           # Enable LAN transport
listen = "/ip4/0.0.0.0/tcp/0"           # Multiaddr to listen on
discovery = "mdns"                       # "mdns" | "kademlia" | "none"
```

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `enabled` | bool | `false` | Enable LAN transport |
| `listen` | string | Inherited from `[mesh] listen` | LAN-specific listen address |
| `discovery` | string | Inherited from `[mesh] discovery` | LAN discovery method |

#### Iroh Scope Array (`[[mesh.iroh]]`)

```toml
[[mesh.iroh]]
enabled = true                           # Enable this Iroh scope
name = "scope-name"                      # Human-readable scope name (used as mesh_id)
invite = "${QMT_INVITE_TOKEN}"           # Invite token to join existing mesh
```

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `enabled` | bool | `false` | Enable this Iroh scope |
| `name` | string | - | Scope identifier (becomes mesh_id when no invite) |
| `invite` | string | - | Invite token to join existing mesh (supports `${VAR}`) |

### Multi-Transport Use Cases

#### Use Case 1: LAN + Personal Internet Mesh

Local development with ability to connect from home:

```toml
[mesh]
enabled = true

[mesh.lan]
enabled = true
discovery = "mdns"

[[mesh.iroh]]
enabled = true
name = "personal"
invite = "${QMT_HOME_INVITE}"
```

**Benefits:**
- Fast LAN connections for local machines
- Access from home via internet mesh
- Single node participates in both networks

#### Use Case 2: Multiple Team Meshes

Participate in multiple internet meshes:

```toml
[mesh]
enabled = true

[[mesh.iroh]]
enabled = true
name = "engineering"
invite = "${QMT_ENG_INVITE}"

[[mesh.iroh]]
enabled = true
name = "data-science"
invite = "${QMT_DS_INVITE}"

[[mesh.iroh]]
enabled = true
name = "devops"
invite = "${QMT_DEVOPS_INVITE}"
```

**Benefits:**
- Single node accessible from multiple teams
- Team-specific mesh isolation
- Centralized node management

#### Use Case 3: LAN with Internet Fallback

Primary LAN mesh with internet access for remote workers:

```toml
[mesh]
enabled = true
auto_fallback = true  # Allow mesh provider discovery fallback

[mesh.lan]
enabled = true
listen = "/ip4/0.0.0.0/tcp/9000"
discovery = "mdns"

[[mesh.iroh]]
enabled = true
name = "remote-access"
invite = "${QMT_REMOTE_INVITE}"
```

### Multi-Transport Routing

When a node participates in multiple meshes, routing considers:

1. **Direct connections**: Prefer direct peer connections
2. **LAN priority**: LAN connections preferred over internet (lower latency)
3. **Scope matching**: Route to peers in same scope when possible
4. **Fallback**: Use relay if direct connection fails

```rust
// Routing considers all active transports
let routes = mesh.get_routes_for_peer(peer_id);
// Returns routes from all transports, ordered by priority
```

### Multi-Transport Security

Each transport maintains separate security context:

- **LAN**: Network-level security (same subnet trust)
- **Iroh scopes**: Cryptographic isolation between scopes
- **Invite tokens**: Per-scope access control
- **Identity**: Same node identity across all transports

```mermaid
flowchart LR
    subgraph Security["Security Layers"]
        LAN["LAN<br/>(Network trust)"]
        Iroh["Iroh Scopes<br/>(Crypto isolation)"]
        Token["Invite Tokens<br/>(Access control)"]
    end
    
    LAN --> Iroh --> Token
```

### Migrating to Multi-Transport

#### From LAN-only to Multi-Transport

**Before (LAN only):**
```toml
[mesh]
enabled = true
listen = "/ip4/0.0.0.0/tcp/0"
discovery = "mdns"
```

**After (LAN + Internet):**
```toml
[mesh]
enabled = true

[mesh.lan]
enabled = true
listen = "/ip4/0.0.0.0/tcp/0"
discovery = "mdns"

[[mesh.iroh]]
enabled = true
name = "remote"
invite = "${QMT_REMOTE_INVITE}"
```

#### From Single Iroh to Multi-Transport

**Before (Single Iroh):**
```toml
[mesh]
enabled = true
transport = "iroh"
invite = "${QMT_INVITE}"
```

**After (Multiple Iroh scopes):**
```toml
[mesh]
enabled = true

[[mesh.iroh]]
enabled = true
name = "primary"
invite = "${QMT_PRIMARY_INVITE}"

[[mesh.iroh]]
enabled = true
name = "secondary"
invite = "${QMT_SECONDARY_INVITE}"
```

### Multi-Transport Best Practices

1. **Name scopes descriptively**: Use meaningful names for Iroh scopes
2. **Environment variables**: Store invites in env vars, not config files
3. **Scope isolation**: Keep different teams/projects in separate scopes
4. **Monitor connectivity**: Check all transports are healthy
5. **Test failover**: Verify behavior when one transport fails
6. **Document topology**: Keep track of which nodes are in which scopes

## Multiaddr Format

Mesh addresses use libp2p multiaddr format:

```
/ip4/<IP>/tcp/<PORT>     # TCP over IPv4
/ip6/<IP>/tcp/<PORT>     # TCP over IPv6
/udp/<PORT>/quic         # QUIC over UDP
/p2p/<PEER_ID>           # Direct peer connection
```

### Examples

```bash
# Listen on all interfaces, port 9000
--mesh=/ip4/0.0.0.0/tcp/9000

# Listen on specific interface
--mesh=/ip4/192.168.1.100/tcp/9000

# Random port (OS-assigned)
--mesh=/ip4/0.0.0.0/tcp/0

# QUIC transport
--mesh=/udp/9000/quic
```

## Invite Token System

QueryMT provides a secure invite token system for dynamically joining meshes, particularly useful for internet-capable iroh transport. This system uses cryptographic signatures to ensure only authorized nodes can join.

### Overview

Invite tokens are **signed grants** that allow nodes to securely join an existing mesh:

- **Cryptographically signed**: Each invite is signed with the host's ed25519 identity keypair
- **Self-verifying**: Joiners can verify the signature offline (no network required)
- **Time-limited**: Tokens expire after configurable duration (default: 24 hours)
- **Use-limited**: Tokens can be single-use or have a maximum use count
- **Role-based**: Tokens grant specific permissions (member vs client role)
- **Shareable**: Compact format fits in QR codes or URLs

### Token Format

Invite tokens are encoded in multiple formats:

1. **Base64url string**: Compact string for CLI usage (~470 characters)
2. **QR code**: Scannable QR code (version 14, 73x73 pixels)
3. **URL format**: `qmt://mesh/join/<base64_token>`
4. **Direct CLI**: Pass token directly to `--mesh-join`

### Creating Invites

#### Via CLI

```bash
# Create invite token (prints token and starts as mesh host)
cargo run --example qmtcode --features remote -- --mesh --mesh-invite

# Create named mesh invite
cargo run --example qmtcode --features remote -- --mesh --mesh-invite="My Agent Mesh"

# Create invite with specific TTL (default: 24h)
cargo run --example qmtcode --features remote -- --mesh --mesh-invite --invite-ttl=7d

# Create invite with multiple uses (default: 1)
cargo run --example qmtcode --features remote -- --mesh --mesh-invite --invite-uses=10

# Unlimited uses
cargo run --example qmtcode --features remote -- --mesh --mesh-invite --invite-uses=0
```

#### Via TOML Configuration

```toml
[mesh]
enabled = true
transport = "iroh"
# Store invite in environment variable
invite = "${QMT_MESH_INVITE}"
```

### Joining via Invite Tokens

#### Via CLI

```bash
# Join using full token string
cargo run --example qmtcode --features remote -- --mesh-join=qmt://mesh/join/eyJpbnZ...

# Join using base64 token directly
cargo run --example qmtcode --features remote -- --mesh-join=eyJpbnZ...

# Join using environment variable
export QMT_MESH_INVITE="eyJpbnZ..."
cargo run --example qmtcode --features remote -- --mesh-join="${QMT_MESH_INVITE}"
```

#### Via TOML Configuration

```toml
[mesh]
enabled = true
# Join mode: when invite is set, transport auto-switches to "iroh"
invite = "${QMT_MESH_INVITE}"
```

### Invite Security Model

#### Ed25519 Identity Keypair

Each node has a persistent identity keypair:

- **Location**: `~/.qmt/mesh_identity.key` (configurable via `identity_file`)
- **Generated**: Automatically on first run
- **Persistent**: Same PeerId across restarts
- **Secure**: Private key never leaves the host

#### Signature Verification

The invite token verification process:

1. **Host creates invite**: Signs invite grant with ed25519 private key
2. **Token shared**: Base64url encoded token shared out-of-band
3. **Joiner receives token**: Decodes and extracts grant + signature
4. **Offline verification**: Verifies signature using inviter's public key (embedded in token)
5. **Connection attempt**: Dials inviter's PeerId via iroh relay network
6. **Mesh join**: Establishes encrypted connection and joins mesh

```mermaid
sequenceDiagram
    participant Host as Mesh Host
    participant Token as Invite Token
    participant Joiner as Joining Node

    Host->>Host: Generate invite grant
    Host->>Host: Sign with ed25519 private key
    Host->>Token: Encode as base64url (~470 chars)
    Token->>Joiner: Share via URL/QR/CLI
    Joiner->>Joiner: Decode and verify signature (offline)
    Joiner->>Host: Dial PeerId via iroh relay
    Host->>Joiner: Establish encrypted connection
    Joiner->>Host: Request mesh membership
    Host->>Joiner: Grant membership (check expiry, use count)
```

### Invite Grant Structure

```rust
pub struct InviteGrant {
    pub version: u8,              // Wire format version (3)
    pub invite_id: String,        // UUID v7 (time-ordered)
    pub inviter_peer_id: String,  // Host's PeerId
    pub mesh_name: Option<String>,// Human-readable mesh name
    pub expires_at: u64,          // Unix timestamp (0 = no expiry)
    pub max_uses: u32,            // Max uses (0 = unlimited)
    pub permissions: InvitePermissions,
}

pub struct InvitePermissions {
    pub can_invite: bool,         // Can create sub-invites?
    pub role: String,             // "member" or "client"
}
```

### QR Code Support

Invite tokens fit in QR codes for easy mobile sharing:

- **Size**: QR version 14 (73x73 pixels)
- **Capacity**: ~470 characters
- **Format**: `qmt://mesh/join/<base64_token>`

```rust
// Generate QR code for invite token
use querymt_agent::agent::remote::qr;

let qr_code = qr::generate_qr(&invite_token)?;
println!("{}", qr_code);
```

### Invite Management

#### Environment Variable Interpolation

TOML configuration supports `${VAR}` syntax for secure token storage:

```toml
[mesh]
enabled = true
invite = "${QMT_MESH_INVITE}"  # Reads from environment
```

```bash
export QMT_MESH_INVITE="eyJpbnZ..."
cargo run --features remote -- --mesh
```

#### Token Lifecycle

1. **Creation**: Host generates signed grant with TTL and use limits
2. **Distribution**: Token shared via secure channel (URL, QR, CLI)
3. **Verification**: Joiner verifies signature offline
4. **Connection**: Joiner connects via iroh relay network
5. **Validation**: Host checks expiry and use count
6. **Membership**: Joiner granted mesh access
7. **Revocation**: Token expires or use limit reached

### Example Workflows

#### Workflow 1: Quick Team Setup

```bash
# Machine A (host): Create invite
cargo run --example qmtcode --features remote -- --mesh --mesh-invite="Dev Team"
# Output: Invite token: qmt://mesh/join/eyJpbnZ...

# Machine B (joiner): Join via token
cargo run --example qmtcode --features remote -- --mesh-join=qmt://mesh/join/eyJpbnZ...
```

#### Workflow 2: QR Code Sharing

```bash
# Generate QR code (save to file)
cargo run --example qmtcode --features remote -- --mesh --mesh-invite > invite.txt
# Scan QR code with mobile app that opens qmt:// URL
```

#### Workflow 3: Environment Variable for CI/CD

```toml
# .env file (gitignored)
QMT_MESH_INVITE=eyJpbnZ...

# config.toml
[mesh]
enabled = true
invite = "${QMT_MESH_INVITE}"
```

### Best Practices

1. **Use short TTLs**: Default 24h is good for temporary access
2. **Limit uses**: Set `invite_uses=1` for single-use tokens
3. **Secure distribution**: Share tokens via encrypted channels
4. **Environment variables**: Store tokens in env vars, not config files
5. **Rotate tokens**: Create new tokens periodically
6. **Monitor usage**: Track invite acceptance in logs

### Security Considerations

✅ **Strong cryptography**: Ed25519 signatures (64 bytes)
✅ **Offline verification**: No network needed to verify token
✅ **Time-limited**: Tokens expire automatically
✅ **Use-limited**: Prevents token reuse
✅ **Role-based**: Granular permission control
✅ **Signed**: Tamper-proof (signature invalid if modified)
✅ **Auditable**: Each invite has unique ID for tracking

⚠️ **Token exposure**: Treat tokens like passwords - don't commit to git
⚠️ **Transport security**: Always use iroh (encrypted) for internet meshes
⚠️ **Revocation**: Tokens cannot be revoked before expiry (use short TTLs)

## Ad-Hoc Invite Join

Use ad-hoc joins when the agent is already running and you want to add a new iroh mesh scope later.

```rust
let mesh = agent.mesh().expect("agent built with mesh support");
let joined = mesh.join(invite_code).await?;

println!("joined mesh {} via {}", joined.mesh_id, joined.inviter_peer_id);
```

The returned `MeshJoinOutcome` reports:

- `mesh_id`: the derived logical scope id
- `mesh_name`: optional invite label
- `inviter_peer_id`: the inviter peer id from the invite
- `already_joined`: whether this join was idempotent

## Remote Agents

Define agents that run on remote mesh nodes:

```toml
# Mesh peer definition
[[mesh.peers]]
name = "gpu-server"
addr = "/ip4/192.168.1.100/tcp/9000"

# Remote agent configuration
[[remote_agents]]
id = "gpu-coder"
name = "GPU Coder"
description = "Coder running on GPU server with fast model"
peer = "gpu-server"
capabilities = ["gpu", "fast-model"]
```

A remote agent is a member of the root's agent list, like any local delegate. The root delegates to it with the same `delegate` tool.

**Resolved on first delegation, no startup wait:**
- Startup does not contact the peer. The agent is listed in the `delegate` tool whether or not its peer is reachable, and a peer that is down or slow to join never delays the root.
- The peer is looked up when the root first delegates to the agent. If it cannot be reached, the delegation fails with an error that names the peer.
- Once the peer appears on the mesh, the next delegation succeeds. No restart is needed.
- The session a delegation opens on the peer is attached to the root, so the peer's activity and permission or elicitation requests reach the client that owns the parent session. It is recorded on the peer with fork origin `delegation` and is not listed as a user session, on either node.

### Remote Delegate

Delegates can run on remote nodes:

```toml
[[delegates]]
id = "remote-coder"
provider = "anthropic"
model = "claude-sonnet-4-5-20250929"
description = "Coder on remote GPU machine"
peer = "gpu-server"  # Routes LLM calls to remote node
tools = ["edit", "write_file", "shell"]
```

**Behavior:**
- LLM calls are routed to the remote node
- Tool execution happens locally on the planner node
- Enables "remote model, local session" pattern

## Identity Management

Each mesh node has a persistent cryptographic identity that ensures stable PeerId across restarts.

### Identity Keypair

- **Algorithm**: Ed25519 (elliptic curve)
- **Location**: `~/.qmt/mesh_identity.key` (configurable)
- **Persistence**: Same PeerId across restarts
- **Auto-generation**: Created automatically on first run

### Configuration

```toml
[mesh]
enabled = true
identity_file = "~/.qmt/mesh_identity.key"  # Default location
```

### Custom Identity Path

```toml
[mesh]
enabled = true
identity_file = "/etc/querymt/mesh.key"  # System-wide
# Or relative to config directory
identity_file = "./mesh.key"
```

### Identity Management Best Practices

1. **Backup identity**: Copy `~/.qmt/mesh_identity.key` to preserve PeerId
2. **Secure storage**: Protect identity file (chmod 600)
3. **Don't share**: Identity contains private key
4. **Regeneration**: Delete file to generate new identity (changes PeerId)

### Node Name

Override the default hostname advertised to peers:

```toml
[mesh]
enabled = true
node_name = "gpu-server-01"  # Human-readable name
```

Useful when:
- OS hostname is meaningless (e.g., "unknown" on mobile)
- Multiple nodes on same machine
- Want descriptive names for peers

## Peer Sharing and Quotas

Joining a mesh authenticates a peer; it does not grant access. Grants are directional and saved on the resource host by peer ID. In `qmacp mesh get PEER_ID`, `outgoing` is what this host shares, and `incoming` is what the peer shares back. An offline peer does not erase its saved outgoing policy.

Every node enforces peer access, however it is started (the agent, the Rust library or the Python binding): a protected request is decided by the sender's grant in one wire format, the sharing protocol. A node started without a policy file keeps grants in memory and loses them when it stops. All nodes must be upgraded together: a peer on a build without the sharing protocol cannot use or serve anything, its requests fail with an error saying its node must run a compatible build, and `querymt/mesh/getPeerAccess` reports its `incoming` status as `incompatible` (the other statuses are `granted`, `denied` and `unavailable`).

Manage grants and quotas through ACP. When the mesh access store is configured, every ACP connection (stdio or WebSocket) can discover the controls, read and change grants and quotas, and receive change notifications. ACP is unauthenticated: qmtcode trusts any connected client. Deployments may run ACP behind a proxy if needed. Built-in ACP authentication is planned separately.

- **Custom:** Select session access and the providers and models the peer may use. Sessions On allows creation, forks, and management of schedules the peer creates. Custom create and fork do not accept a caller-selected host path or inherit an existing checkout. Filesystem access requires session access and permits confined file operations. Shell: allows the unsandboxed shell. It defaults to Off and requires Filesystem. Custom does not enable unclassified hooks. Cold resumes and same-host child startup are refused when the host cannot initialize them without unclassified effects.
- **Full:** Grants the supported shell, session, filesystem, and provider capabilities. Existing host approvals still apply.
- **Revocation:** Changing a grant stops further authorized delivery and affected work at the next supported boundary. It does not recall previously delivered content or undo completed effects.

### Default Access

Access is one-way: each node decides what it gives the nodes that call it. Running a remote session needs session access on the remote node. Running that session with a model on your own node also needs your node to give the remote node access to that model, because the remote node calls back to your node for each request. With session access below Full, you can pick a model on your own node or on a third node for a remote session; the remote node's own models need Full.

### Models on a third node

A remote session can use a model on a node that is neither the session host nor you: you prompt an agent on a phone that runs on a GPU server. Selecting the model needs only session access on the host. Using it needs one of two things:

- **A model pass (any grant with session access).** Your node signs a short-lived pass (one hour, no renewal) when you prompt, if the model node reports that it shares the model with you. The pass names the session host, the model node, the provider, the model and the session. The host sends it with each inference request. The model node checks your grant, charges your quotas and stops the stream if you lose access, and needs no grant for the host. The host checks neither its own model grant nor its quotas for that turn.
- **Full access on the host, without a pass.** The host then calls the model node under its own grant there, which that node authorizes and meters.

Below Full, a turn without a pass is refused, including turns started by a schedule. A pass is never a reason to fall back: a pass that does not match the turn, an expired pass, or a model node that does not confirm that it charges you refuses the turn, and the host does not use its own access. Passes need the grant-aware protocol, so a model node on a build without passes cannot serve them. The host is trusted with your access to what the pass names until it expires, within your grant and quotas on the model node; it can already see the conversation. The model node checks the pass on every contract and inference request, so expiry refuses new requests. It does not cut a stream that is already running: that stream ends when it finishes, when your grant or quotas change, or when its lease lapses. A queued input that waits longer than the pass lives is refused when its turn starts. Chains of passes, renewal while a turn runs, passes for scheduled work and a revocation list are not supported.

```mermaid
sequenceDiagram
    participant P as You (prompter)
    participant H as Session host
    participant M as Model node
    P->>H: Prompt with a pass for this session and model
    H->>H: You have session access; the pass names this host and session
    H->>M: Contract and inference request with the pass
    M->>M: Your grant allows the model; reserve against your quotas
    M-->>H: Stream, stopped if your access is removed
    H-->>P: Session events
```

#### Recipes in the model catalog

A node that holds [model recipes](../core/recipes.md) offers them to its peers in the provider catalog, next to its models: one entry `<provider>/recipe:<id>` for each recipe and each provider that runs it. The entry carries a summary (title, status, variants, whether the recipe's files are ready on this node, whether it fits this machine, whether the provider supports it, the model it resolves to and the context window it sets), never the recipe document, its options or its source. A recipe whose provider type no configured provider has is not offered, and neither is one on a host-added provider whose pinned artifact is not trusted and loaded on this node.

A recipe entry follows the peer's grant by the model it **resolves to**, not by its id. A Full grant covers it; a Custom grant covers it when the provider is listed and the grant lists the recipe's weights (a grant that lists only `recipe:` ids covers nothing); otherwise the entry is not in the catalog the peer gets, and a request for it is refused as a request for the weights would be.

For a session on another host, your node checks a third node's recipe when you select it, with your access to that node, so the host needs no access there and need not see the recipe. If your node does not see the recipe, the host checks it with its own access. A [model pass](#models-on-a-third-node) for a recipe names the recipe, not its weights: it covers whatever that recipe runs when a request arrives. If the recipe is edited to run other weights while the pass is valid, requests run those weights when your grant covers them, counted against their quota, and are refused otherwise.

A chat request for `recipe:<id>[@<variant>]` is resolved on this node, before the grant is checked: it runs the node's current recipe with its options. The request can override only the inference options `temperature`, `top_p`, `top_k`, `max_tokens`, `reasoning_effort`, `reasoning_budget_tokens` and `system`; any other option, such as `n_ctx`, is ignored and the recipe's value stands. The grant and the quotas are those of the resolved model, so the request is counted against the quota of the weights. A recipe that cannot be used fails with the recipe's error (`recipe_unknown`, `recipe_variant_unknown`, `recipe_not_downloaded`, `recipe_not_supported`, `provider_not_trusted`, `provider_unavailable`) and its detail, only for a peer whose grant reaches the provider and covers the model the recipe runs now (any other gets `mesh_access_denied`). A recipe this node does not have runs no model to check, so `recipe_unknown` is told to every peer whose grant reaches the provider. The model is opened from the files in this node's cache, by path, so a peer's request downloads nothing: a file that is gone by then fails with `recipe_not_downloaded`, and a recipe that names no projector uses one cached beside the model or runs as text only. The catalog is asked when a request is admitted; a model that stops being shared does not end a request that is running, revoking the grant does. No file or provider build is downloaded for a peer, and there is no request for a peer to add, remove, download, trust or cancel a recipe. A node that predates recipes ignores the catalog key and refuses `recipe:<id>` as an unknown model.

A peer without a saved grant gets the union of the host defaults that currently apply to it. A saved grant, including No access, always replaces the defaults. `outgoing.source` reports which applies: `{"kind":"explicit"}` or `{"kind":"default","defaults":["lan","trust:acme"]}`. `querymt/mesh/clearPeerAccess` (`version`, `peer_id`, `expected_revision`) removes a saved grant and keeps its quotas. Defaults are not saved and do not change the revision; they follow live connections and end when the peer disconnects.

**LAN access (zeroconf).** `lan_access` applies to peers with a live connection from a private-network address: RFC 1918, loopback, IPv4/IPv6 link-local, or IPv6 unique-local. Public addresses, including CGNAT ranges such as Tailscale's `100.64.0.0/10`, do not qualify. The default is `"none"`. On a network you trust, turn it on with `--mesh-lan-access=full` (or `QMT_MESH_LAN_ACCESS=full`):

```toml
[mesh]
enabled = true
lan_access = "full"   # or "none", or a custom grant table
# lan_access = { mode = "custom", sessions = false, filesystem = false, providers = [
#   { provider_id = "llama_cpp", models = { mode = "all" } },
# ] }
```

`full` shares sessions, workspace files, the unsandboxed shell, and every model with anyone who can reach the node from such an address. Keep the ACP and dashboard listeners on loopback: ACP is unauthenticated.

**Trust scopes (offline, enterprise).** A trust scope gives its members access on every host that lists it, over LAN or Iroh, without an internet connection or per-peer grants. An authority key signs a token for each member's peer ID. The authority does not need to be online.

```sh
# On the authority machine (its mesh identity signs; default lifetime 30d):
qmtcode --mesh-trust-issue=12D3KooWMember... --mesh-trust-scope=acme-eng --mesh-trust-ttl=90d
```

```toml
# Every host that grants access to the scope, and every member:
[[mesh.trust]]
name = "acme-eng"
authority = "12D3KooWAuthority..."   # peer ID printed by --mesh-trust-issue
access = { mode = "custom", sessions = false, filesystem = false, providers = [
  { provider_id = "llama_cpp", models = { mode = "all" } },
] }                                    # what this host gives members (default "none")
token = "${QMT_TRUST_TOKEN}"           # this node's token, if it is a member
```

A member presents its tokens on each new connection. The host accepts a token only if it was issued to the authenticated sender for a configured scope and authority and has not expired. The membership lasts for that connection, or until the token expires. To revoke a member, let its token expire, remove the scope, or save an explicit grant for its peer ID. Only token lifetime limits a stolen identity key, so issue short-lived tokens and rotate them. For a locked-down deployment, leave `lan_access = "none"` and rely on trust scopes: unlisted peers can discover the node but get nothing.

Provider-wide and model-specific quotas both apply to a Custom inference request. Direct mesh calls and hosted turns share the same balance on the resource host. Quotas default to unlimited, and Full access does not use saved Custom quotas.

Finite quotas use the same reservation estimate for every provider: estimated prompt tokens, including configured system text and tool definitions, plus the effective output cap. A request's `max_tokens` overrides the configured cap only if the bound provider supports it. The host caps the estimate at the context window its provider reports (a llama.cpp model reports the `n_ctx` it was configured or fitted with), else at the model's context limit from models.dev. Only if the provider reports no window and the model is absent from models.dev does it use the profile context middleware's `fallback_max_tokens`, if present. The reported window also reaches the requesting node with the provider contract, so a session on a hosted model sees the host's window. With no applicable ceiling the estimate is uncapped; missing metadata is not a reason to refuse inference. Context overrides do not affect this calculation, media gets no separate allowance, and every token kind counts equally.

A request can start if every applicable finite quota has capacity left after settled usage and outstanding reservations. The host reserves the entire estimate in all scopes or none. Requests can run in parallel, and the last admitted request can reserve more than is left. The host charges actual usage even when it exceeds the estimate, without treating it as a model fault. If usage is missing or incomplete, it charges the reservation as estimated usage by default; programmatic callers can select the estimated prompt instead, without a user-facing setting.

Running inference can finish when a quota is exhausted or a cap is lowered; new attempts are denied while any applicable scope has no capacity. Grant revocation still applies. Daily, weekly, and monthly windows reset on UTC boundaries without rollover. Resetting or reconfiguring a scope can be refused while it has an outstanding attempt.

The host stores grants, quota limits, and settled usage in `mesh_state.json` version 2. Version 1 files upgrade with empty peer access. A crash forgets the charge of requests in flight. Older builds saving `mesh_state.json` drop the peer-access section.

Use `qmacp mesh nodes`, `mesh get`, `mesh set`, `mesh set-quota`, `mesh reset-quota`, and `mesh watch`. For a finite quota, pass `--tokens` as a positive whole-token count, either as an integer (`2500000`) or with a decimal `k` (thousands) or `M` (millions) suffix (`500k`, `2.5M`). Values that represent fractions of a token are rejected, not rounded. Omit `--window` with `--operation update` to keep the existing quota cadence.

Writes require the current `outgoing.revision`; after a conflict, read the policy again before choosing whether to retry. Notifications are refresh hints, not policy snapshots. The JSON storage format version is separate from the mesh access ACP protocol version. For ACP client integration, `scripts/generate-types.sh` emits the versioned peer-access types in `target/generated/types.ts`.

## Session Management

### Creating Remote Sessions

```rust
use querymt_agent::prelude::*;

// Create session on remote node
let remote_session = agent
    .create_remote_session("gpu-server", "coder")
    .await?;

// Attach to remote session
let session = agent.attach_remote_session(remote_session).await?;

// Use session normally
let response = session.chat("Hello!").await?;
```

### Listing Remote Nodes

Use `list_remote_nodes()` to discover available mesh peers and their capabilities:

```rust
// List available mesh nodes
let nodes = agent.list_remote_nodes().await;
// Returns Vec<NodeInfo> with peer_id, name, scopes, and provider info
```

### Attaching Existing Sessions

Attach to a session running on another node through the embedded ACP dashboard or the `attach_remote_session` API.

### Forking Sessions

Create a copy of a remote session at a specific message point:

```rust
// Fork remote session at specific message
let response = agent
    .fork_remote_session(&node_manager_ref, source_session_id, message_id)
    .await?;
```

The fork is created on the node that owns the source session, so it is a remote session too. The owner resolves the target with the same rules as a local fork: an explicit message must belong to the source session, otherwise the request fails with `-32602` and nothing is created.

ACP clients get the same behaviour from `session/fork`: for a session hosted on another node the request is sent to its owner (with `cursorId`, when given), and the returned fork is attached on the forking node, so it can be loaded like any remote session. The owner's refusals (an invalid target, a read-only source) come back with the same error code and data as a local fork. Workspace options in the request's `_meta` are not carried over the mesh and the request is rejected with `-32602` instead of silently forking without them. See [session cursors and fork at a cursor](api_reference.md#session-cursors-and-fork-at-a-cursor).

A node that runs an older build cannot decode a fork request that has a cursor or no target, so such a request fails instead of forking elsewhere; a request with only a message id works with both.

**Use cases:**
- **Branching conversations**: Try different approaches from same starting point
- **Experimentation**: Fork to test risky changes without affecting original
- **Collaboration**: Team members fork to work on different aspects
- **Rollback**: Fork from known good state if current path isn't working

### Resuming Sessions

Reconnect to sessions across node restarts or disconnections:

```rust
// Resume existing session by ID
let response = agent
    .resume_remote_session(&node_manager_ref, session_id)
    .await?;
```

**Recovery semantics:**
- **Durable identity**: a remote bookmark is the authoritative local record for a remote session (session ID, node, metadata). A bookmarked session is never replaced by a locally created session, and its cached history stays readable while the host is offline.
- **One recovery algorithm**: opening, explicit reconnect, operation recovery, extension attach, and startup reattach all share a single connection coordinator with per-reason time budgets (open 5s, reconnect/attach 15s, operation recovery 10s by default) and per-session single-flight, so concurrent load/prompt/runtime queries share one recovery attempt.
- **Connected is verified**: an attachment is reported connected only after the control path (bounded health check) and the event-delivery path (direct relay capability acknowledged after forwarder installation; a generation-specific DHT relay name remains as a compatibility fallback) both succeed. A failed candidate never replaces a working attachment, and delayed failures from an old attachment generation cannot detach a newer one.
- **Stale attachments are replaced once**: when the owner restarts, a node that still holds an attachment to one of its sessions has no signal that the old actor is gone. The owner refuses a request that names an actor id it no longer exports (or that now belongs to another kind of actor or another session) as "actor not running, not delivered". Loads, reads and operations then replace the attachment once by resolving the session on its owner again and repeat the request once on the replacement; a second failure is returned to the caller.
- **Attachments are verified on next use after a lost connection**: when the connection to a session's owner is lost, the attachment stays installed but is marked unverified. Before the next load of, operation on, or client subscription to that session, the attaching node asks the owner whether the session is still served and whether this attachment's live event delivery is still registered. It keeps the attachment if both hold and replaces it otherwise. A session that nothing uses after the outage stays unverified and shows no live events until its next use; any load, operation or subscription repairs it.
- **Missed events are backfilled exactly once**: reconnect captures a durable synchronization checkpoint before subscribing. Live delivery cannot advance this checkpoint; each successfully persisted historical page advances it, so an interrupted backfill resumes safely after either process restarts. New events publish to subscribers, and completion refreshes the host-ordered transcript in place. Cursorless sessions fetch authoritative host pages from the beginning. Legacy rows remain stored, but the completed source-identified snapshot supersedes them in the remote transcript without guessing their source sequences.
- **Acknowledged submissions**: interactive turns submit with a `client_input_id`; the session actor caches accepted receipts for bounded same-actor retry safety, not cross-restart exactly-once. The draft is cleared only after a receipt or matching durable acceptance event. Failed inputs remain visible; lost acknowledgements are labelled "Delivery status unknown" and offer Refresh / Reconcile rather than automatic resend.
- **Explicit connection state**: session summaries and `session_loaded` carry `connecting | connected | disconnected`. Connection changes are ephemeral signals; conversation events remain durable.

### Remote Session Lifecycle

```mermaid
stateDiagram-v2
    [*] --> Created: create_remote_session()
    Created --> Active: First message
    Active --> Active: Messages
    Active --> Forked: fork_remote_session()
    Active --> Suspended: Node restart/disconnect
    Suspended --> Active: resume_remote_session()
    Active --> Archived: Explicit close
    
    state Active {
        [*] --> Processing
        Processing --> Waiting: Tool execution
        Waiting --> Processing: Tool complete
        Processing --> Streaming: LLM response
        Streaming --> Processing: Stream complete
    }
```

### Offline History, Ambiguous Delivery, and Compatibility

**Offline-first opening.** Opening a bookmarked remote session loads the cached audit history from the local event journal first and reports `disconnected` when the host is unreachable (bounded open-time recovery, ~5s by default). The frontend keeps the URL, cached transcript, and pending draft, shows a reconnect banner, and offers an explicit Reconnect action. Unknown IDs return a structured `session_not_found` error; a session that is both a local row and a remote bookmark returns a structured `session_location_conflict`.

**Typed failures and ambiguous delivery.** Remote transport failures are classified by kind and delivery certainty (`not_delivered` / `unknown`) — never by error-message text:

- Idempotent reads and proven pre-delivery failures may reconnect and retry once, including against a replacement actor. Ambiguous keyed submissions may retry only against the same actor, with the same `client_input_id`; materializing a different actor never authorizes an ambiguous resend.
- Ambiguous failures on non-idempotent operations (legacy `Prompt`, unkeyed submissions, undo/redo, mode/model changes) are never replayed; connectivity is restored and a structured `submission_outcome_unknown` result is returned instead.
- Remote handler/provider errors are delivered results, not transport failures, and are never retried.
- Protocol mismatch and serialization failures are never retried.

**All nodes must be upgraded together.** Session requests carry the id of the session they are meant for and are served only over the sharing protocol, and session history moves only through chunked transfer; the paged history request, the fallback to it and the memory of which owners support chunks are gone. Mixed-version meshes are not supported: a request that another node does not serve (an owner on an older build) fails with `RemoteNodeUpgradeRequired` naming that node, and is not retried, replaced or answered by another request. Legacy `LoadSession`/`AttachRemoteSession` remain supported wrappers over the unified open operation, and legacy `prompt` RPCs are fulfilled with acknowledged submissions.

**All nodes of a mesh must run a build with the same session messages.** Session messages travel under the ids `querymt::session::<Name>` (for example `querymt::session::Prompt`, `querymt::session::SubmitInput`, `querymt::session::Subscribe`); builds before this change used `querymt::<Name>`. Each request names its session, and an event subscription must carry a direct reference to the subscriber's event relay (a relay named only by its DHT name is not looked up any more). A node does not serve the ids of the other form: it answers "unknown message", and nothing runs. The attaching node reports this as the incompatible-build error `RemoteNodeUpgradeRequired`: an ACP error with code `-32603`, `data.category = "remote_upgrade_required"`, `data.node` set to the node to upgrade, and the message `remote node '<node>' must be upgraded: it runs an incompatible build`. The error is not retried and does not replace an existing attachment. Upgrade every node of the mesh to the same agent version. A model selection that the owner refuses is reported in session replies as `ModelSelectionRejected` (formerly `RecipeRejected`), with the same ACP error.

### Session Interactions

Tool permission requests and form questions (elicitation) follow the same lifecycle whether a session runs on the local agent or on a remote mesh node. A client never needs location-specific handling.

1. **Request.** The session registers a pending interaction on its host node and emits a durable event (`PermissionRequested` or `ElicitationRequested`). The event is relayed to every attached client through the normal event path.
2. **Delivery.** The transport the client is connected to (WebSocket or stdio) claims the delivery through the session and sends a standard ACP request: `session/request_permission` or `elicitation/create`. Claims, re-delivery and recovery go through the session actor, so a question from a remote session is discoverable and answerable through the local agent the client is connected to.
3. **Resolution.** The client's answer is submitted to the owning session. Only the first valid answer for an interaction is accepted; later answers get a not-pending or stale result. An invalid form answer is rejected, the tool keeps waiting and the question is re-delivered for correction.
4. **Retirement.** Cancelling the run, or the tool exiting, retires the interaction. A late answer is rejected as not pending and a reconnect cannot revive it.

Every form question that was announced with `ElicitationRequested` ends with exactly one durable `ElicitationResolved` event carrying the same `elicitation_id` and an outcome of `accepted`, `declined` or `cancelled`. Built-in questions and skill approvals also record the selected option labels. The content of MCP server elicitations is never recorded. ACP clients receive no notification for it; it is a journal record.

Sessions and prompts carry no per-connection client bridge. `session/prompt` works the same for remote sessions as for local ones.

**Unanswered permission waits.** A permission-required tool call that is not decided by a session allow, tool policy or hook waits for an explicit user answer. It is not granted because no client is attached, delivery failed, the client disconnected, the response timed out or the answer was malformed. The request stays pending and is delivered again to the next authorized client that attaches.

> **Unattended runs.** Scheduled or headless runs that previously relied on implicit auto-grant now stay paused at the first unanswered permission until a user answers or the run is cancelled. Restrict the enabled `tools` list, list only the intended tools in `[agent.permissions]` and set `timeout_sec` so unanswered prompts are rejected, or add `permission_request` hooks that allow or deny explicitly for those runs. See [Hooks](hooks.md).

**Session allow.** Answering "Allow for this session" applies to later calls of the same server-qualified tool in that session, for local and remote sessions alike. It is never offered for `always_ask` tools or hook asks, and rejections are not remembered.

**Editor workspace queries.** The `language_query` tool needs a locally hosted session with an attached editor connection. For a session on a remote node it returns an "unavailable" result that names remote sessions, and the run continues.

**All nodes must be upgraded together.** This contract adds new session messages to the mesh wire protocol. Mixed-version meshes are not supported, and there is no fallback to bridge-based or auto-granted behavior. If the local agent attaches to or prompts a session on a node that lacks the interaction messages, the operation fails with `RemoteNodeUpgradeRequired`. Clients receive it as an ACP error (code `-32603`) with `data.category = "remote_upgrade_required"` and `data.node` set to the outdated node. Upgrade that node, and every other node in the mesh, to the same agent version. Rolling back means reverting the agent on all nodes together.

**Prompt response ordering.** The response to `session/prompt` is sent only after the requesting connection has delivered every `session/update` the prompt produced, for remote-hosted sessions as well as local ones. The wait is bounded: if the relay disconnects, the connection lags and cannot fully recover, or the 30 second safety limit passes, the response is sent anyway and a warning is logged. See [Event ordering across nodes](#event-ordering-across-nodes).

### Session Persistence

Remote sessions are persisted on the host node:

```toml
# On remote node (host)
[agent]
db = "/path/to/sessions.db"  # Session storage
```

**Persistence features:**
- **SQLite storage**: Sessions stored in SQLite database
- **History preservation**: Full message history with metadata
- **Tool results**: Tool execution results preserved
- **Context snapshots**: Compacted context stored for recovery

### Error Handling

#### Connection Failures

Remote operations may fail due to network issues, peer unavailability, or timeout. Check logs for specific error details and adjust `request_timeout_secs` or `stream_reconnect_grace_secs` as needed.

#### Stream Disconnections

```rust
// Configure graceful handling
[mesh]
stream_reconnect_grace_secs = 120  # Wait 2 minutes for reconnection
```

During stream disconnection:
1. **Buffer messages**: Messages buffered locally
2. **Attempt reconnect**: Automatic reconnection attempts
3. **Grace period**: Configurable wait time (default: 120s)
4. **Resume or fail**: Either reconnects successfully or fails gracefully

### Best Practices for Remote Sessions

1. **Use descriptive session IDs**: Makes it easier to resume
2. **Regular checkpoints**: Fork sessions before major changes
3. **Monitor node health**: Check node availability before delegation
4. **Handle failures gracefully**: Implement fallback to local execution
5. **Set appropriate timeouts**: Balance responsiveness vs reliability
6. **Use session names**: Add metadata to identify sessions

## Routing

### Routing Table

The mesh maintains a routing table that maps agents to nodes:

```rust
pub struct RoutingPolicy {
    pub agent_id: String,
    pub provider_target: RouteTarget,
    pub resolved_provider_node_id: Option<String>,
}

pub enum RouteTarget {
    Local,           // Run locally
    Peer(String),    // Run on specific peer
    Any,             // Run on any available peer
}
```

### Routing Snapshot

```rust
// Load routing snapshot
let snapshot = routing_handle.load();

// Get routing policy for an agent
if let Some(policy) = snapshot.get(&agent_id) {
    match &policy.provider_target {
        RouteTarget::Peer(peer_id) => {
            // Route LLM calls to peer
        }
        RouteTarget::Local => {
            // Run locally
        }
        RouteTarget::Any => {
            // Use any available node
        }
    }
}
```

## Use Cases

### 1. GPU-Accelerated Coding

```mermaid
flowchart LR
    subgraph Local["Local Machine (CPU)"]
        PA["Planner Agent<br/>(Lightweight)"]
        LM[Local Model]
    end
    subgraph Remote["Remote Machine (GPU)"]
        CA["Coder Agent<br/>(GPU-accelerated)"]
        GM[GPU Model]
    end

    PA -->|"Delegates task"| CA
    PA -->|"LLM calls<br/>(routed to GPU)"| GM
    CA -->|"Fast model inference"| GM
```

**Configuration:**
```toml
[mesh]
enabled = true

[[mesh.peers]]
name = "gpu-server"
addr = "/ip4/192.168.1.100/tcp/9000"

[[delegates]]
id = "gpu-coder"
provider = "anthropic"
model = "claude-sonnet-4"
peer = "gpu-server"
tools = ["edit", "write_file", "shell"]
```

### 2. Distributed Team Collaboration

```mermaid
flowchart TD
    S1["Session 1<br/>(Feature A)"]
    S2["Session 2<br/>(Feature B)"]
    S3["Session 3<br/>(Feature C)"]
    SS[("Shared State")]

    S1 & S2 & S3 <--> SS
```

**Benefits:**
- Share session state across team members
- Collaborate on same codebase
- Real-time synchronization

### 3. Load Distribution

```mermaid
flowchart LR
    subgraph LB["Load Balancer Node"]
        SR["Session Router<br/>- Distribute<br/>- Monitor"]
    end
    subgraph WN["Worker Nodes"]
        W1["Worker 1<br/>(Handle Tasks)"]
        W2["Worker 2<br/>(Handle Tasks)"]
    end

    SR --> W1 & W2
```

**Configuration:**
```toml
[mesh]
enabled = true
discovery = "kademlia"

[[mesh.peers]]
name = "worker1"
addr = "/ip4/10.0.0.1/tcp/9000"

[[mesh.peers]]
name = "worker2"
addr = "/ip4/10.0.0.2/tcp/9000"
```

### 4. Specialized Hardware

```mermaid
flowchart LR
    subgraph DM["Development Machine"]
        DA[Development Agent]
    end
    subgraph SN["Specialized Nodes"]
        GPU[GPU Worker]
        TPU[TPU Worker]
        FPGA[FPGA Worker]
    end

    DA --> GPU & TPU & FPGA
```

## Streaming Stability

QueryMT includes robust streaming stability features for handling network interruptions and maintaining reliable LLM streaming across the mesh.

### Stream Reconnection

When a remote streaming connection is interrupted, QueryMT automatically attempts reconnection:

```toml
[mesh]
# Grace period for stream reconnection (default: 120 seconds)
stream_reconnect_grace_secs = 120
```

**Reconnection behavior:**

1. **Detection**: Stream interruption detected via heartbeat timeout
2. **Buffering**: Messages buffered locally during disconnection
3. **Reconnection attempts**: Automatic reconnection with exponential backoff
4. **Grace period**: Configurable wait time before failing (default: 120s)
5. **Resume or fail**: Stream resumes or fails gracefully after timeout

```mermaid
sequenceDiagram
    participant Client as Client Node
    participant Stream as Stream Handler
    participant Remote as Remote Node

    Client->>Stream: Start streaming request
    Stream->>Remote: Initiate stream
    
    loop Stream Active
        Remote->>Stream: Stream chunks
        Stream->>Client: Forward chunks
    end
    
    Note over Stream,Remote: Network interruption
    Stream->>Stream: Detect disconnection
    Stream->>Stream: Buffer messages
    Stream->>Remote: Attempt reconnection
    
    alt Reconnect Success
        Remote->>Stream: Resume stream
        Stream->>Client: Continue forwarding
    else Reconnect Timeout
        Stream->>Client: Fail gracefully
    end
```

### Streaming Timeouts

QueryMT distinguishes between different timeout scenarios for better reliability:

#### Request Timeout

Timeout for non-streaming mesh requests (e.g., compaction, metadata queries):

```toml
[mesh]
# Timeout for non-streaming requests (default: 300 seconds = 5 minutes)
request_timeout_secs = 300
```

**Use cases:**
- Agent metadata queries
- Session operations (create, fork, list)
- Model listing
- Node info requests

#### Streaming Behavior

For streaming LLM responses:

- **First-chunk timeout**: The mesh waits for the first response chunk after initiating a stream
- **Idle detection**: Monitors for stalled streams during streaming
- **Reconnection**: If a stream disconnects, the system attempts reconnection within the `stream_reconnect_grace_secs` window

These behaviors are managed internally by the mesh transport. Configure the grace period for reconnection:

```toml
[mesh]
stream_reconnect_grace_secs = 120  # Wait 2 minutes for reconnection (default)
```

### Transient Disconnect Handling

QueryMT gracefully handles temporary network issues:

#### Symptoms of Transient Disconnects

- Brief network interruptions (WiFi switching, VPN reconnect)
- Packet loss
- Temporary DNS failures
- NAT re-binding

#### Handling Strategy

```rust
// Automatic retry with backoff
const MAX_RETRIES: usize = 3;
const INITIAL_BACKOFF: Duration = Duration::from_secs(1);

for attempt in 0..MAX_RETRIES {
    match send_request().await {
        Ok(response) => return Ok(response),
        Err(e) if e.is_transient() => {
            let backoff = INITIAL_BACKOFF * 2u32.pow(attempt as u32);
            tokio::time::sleep(backoff).await;
            continue;
        }
        Err(e) => return Err(e),
    }
}
```

#### Configuration for Unstable Networks

For networks with frequent interruptions:

```toml
[mesh]
# Increase timeouts for unreliable networks
request_timeout_secs = 600  # 10 minutes
stream_reconnect_grace_secs = 300  # 5 minutes
```

### Mesh Provider Stability

For remote model providers in the mesh:

#### Fallback Strategies

Configure automatic fallback when remote providers fail:

```toml
[mesh]
# Allow fallback to mesh provider discovery
auto_fallback = true
```

**Fallback chain:**
1. Try primary remote provider
2. If unavailable, try other providers in mesh
3. If all remote providers fail, use local provider
4. If local provider fails, return error

### Monitoring Stream Health

#### Log Monitoring

Enable detailed stream logging:

```bash
# Enable mesh stream logging (the mesh logs under `querymt_agent_mesh`)
RUST_LOG=querymt_agent_mesh=debug cargo run --features remote -- --mesh

# Enable debug logging for every querymt-agent crate (prefix match)
RUST_LOG=querymt_agent=debug cargo run --features remote -- --mesh

# Enable all libp2p logging
RUST_LOG=libp2p=info,querymt=debug cargo run --features remote -- --mesh
```

**Key log messages:**
- `Stream reconnected successfully` - Good
- `Stream reconnection timeout` - Check network
- `Provider health check failed` - Provider issue
- `Transient disconnect detected` - Network instability

#### Metrics to Watch

| Metric | Healthy | Warning | Critical |
|--------|---------|---------|----------|
| Stream reconnection rate | < 1% | 1-5% | > 5% |
| Average latency | < 100ms | 100-500ms | > 500ms |
| Provider availability | > 99% | 95-99% | < 95% |
| Error rate | < 0.1% | 0.1-1% | > 1% |

### Best Practices for Streaming Stability

1. **Set appropriate timeouts**: Balance responsiveness vs reliability
   - Fast networks: Lower timeouts (30-60s)
   - Slow/unreliable: Higher timeouts (120-300s)

2. **Monitor reconnection rates**: High rates indicate network issues

3. **Use health checks**: Implement periodic provider health checks

4. **Implement client-side buffering**: Buffer messages during reconnection

5. **Provide user feedback**: Show reconnection status in UI

6. **Test network resilience**: Simulate network failures in testing

7. **Log stream events**: Enable detailed logging for debugging

8. **Configure per-network**: Adjust settings for different network conditions

9. **Use exponential backoff**: Prevent thundering herd on reconnection

10. **Graceful degradation**: Fall back to local execution when mesh fails

### Troubleshooting Streaming Issues

#### Symptom: Frequent Stream Timeouts

**Possible causes:**
- Network latency too high
- Remote node overloaded
- Timeout values too low

**Solutions:**
1. Increase `stream_reconnect_grace_secs`
2. Check remote node health
3. Reduce mesh complexity
4. Use closer geographic nodes

#### Symptom: Stream Never Reconnects

**Possible causes:**
- Network partition
- Remote node crashed
- Identity mismatch

**Solutions:**
1. Check network connectivity
2. Verify remote node is running
3. Check mesh peer configuration
4. Restart mesh on affected nodes

#### Symptom: High Latency During Streaming

**Possible causes:**
- Network congestion
- Too many hops in mesh
- Provider overload

**Solutions:**
1. Check bandwidth utilization
2. Optimize mesh topology
3. Load balance across providers
4. Use LAN transport when possible

## Security

### Peer Authentication

Mesh nodes authenticate using libp2p's built-in peer ID system:

```rust
// Each node has a unique peer ID
let peer_id = mesh.peer_id();

// Connections are authenticated
// Only known peers can connect
```

### Firewall Configuration

Required ports for mesh networking:

| Direction | Port | Protocol | Purpose |
|-----------|------|----------|---------|
| Inbound | 9000 (default) | TCP | Mesh connections |
| Outbound | Any | TCP/UDP | Peer discovery |

**Example firewall rules:**

```bash
# Allow inbound mesh connections
ufw allow 9000/tcp

# Allow outbound connections
ufw allow out 9000/tcp
```

### NAT Traversal

For nodes behind NAT:

1. **Port forwarding**: Forward mesh port to internal node
2. **UPnP**: Enable UPnP for automatic port forwarding
3. **Relay**: Use libp2p relay servers

## Monitoring

### Node Status

```rust
// Get local node info
let peer_id = mesh.peer_id();
let listen_addrs = mesh.listen_addresses();

println!("Local peer ID: {}", peer_id);
println!("Listening on: {:?}", listen_addrs);

// Get connected peers
let peers = mesh.connected_peers().await;
println!("Connected to {} peers", peers.len());
```

### Iroh Transport Diagnostics

The `querymt/mesh/status` response includes an optional `iroh` snapshot. It is
`null` for disabled/LAN-only runtimes. For an iroh endpoint it contains:

- `closed`: whether the endpoint has shut down.
- `relays`: home relay URLs, connected state, the last human-readable error, and
  an optional `auth_denied_reason` from relay authentication.
- `metrics`: optional cumulative relay and address-lookup counters.

Snapshots read the current relay-status watcher on demand and create no observer
task. Empty relay status can mean initial startup or disabled relays. Relay
failure does not imply that direct peer connections have failed. Relay auth denial
is distinct from mesh admission/invite rejection; its reason is for display, not
programmatic string matching. Treat these diagnostics as operational information
and do not expose them to untrusted clients.

Enable counters with `querymt-agent`'s `remote-metrics` feature (which includes
`remote`), or `querymt-remote`'s `iroh-metrics` feature (which includes `kameo-mesh`).
The adapter also offers an independent `metrics` feature. Without the remote
metrics feature, `metrics` is `null`, not a misleading set of zero counters.
Counters include successful/failed/closed/rate-limited relay connections, total
and failed lookups, and results/errors for N0's `dns` and `pkarr` services.
Counters are decimal strings to preserve 64-bit precision in JavaScript clients.
They reset when the endpoint restarts and are not an atomic cross-counter sample.
Rate-limited connections count affected connections, not individual warnings.

Rust callers can use `MeshHandle::iroh_diagnostics()` or
`MeshRuntimeHandle::iroh_diagnostics()`. These diagnostics do not change peer
liveness, authorization, routing, or application reconnect/backoff behavior.
Batched unreliable datagrams are deliberately not used for actor/provider traffic.

### Event Logging

Enable mesh logging:

```bash
# Enable libp2p logging
RUST_LOG=libp2p=info cargo run --features remote -- --mesh
```

### Metrics

Key metrics to monitor:

- **Connected peers**: Number of active connections
- **Latency**: Round-trip time to peers
- **Bandwidth**: Data transfer rates
- **Session count**: Number of sessions per node

## Troubleshooting

### Cannot Connect to Peer

**Symptoms:** Mesh node shows no connected peers

**Solutions:**
1. Check firewall allows mesh port
2. Verify peer address is correct
3. Ensure peer is running and listening
4. Check NAT/firewall configuration

### High Latency

**Symptoms:** Slow responses from remote agents

**Solutions:**
1. Check network bandwidth
2. Reduce mesh complexity (fewer peers)
3. Use closer geographic nodes
4. Increase `request_timeout_secs`

### Loading a model on a remote node

**Symptoms:** The first request to a model on another node is slow or fails, and a retry works.

The node that serves a model loads it when a request needs it and it is not in memory: the first request after the node started, or after another request made it load a different model. A large model can take minutes. The serving node answers each call within the requesting node's control timeout (10 seconds) that the model is still loading, and keeps loading it. The requesting node asks again until the model is up or `request_timeout_secs` has passed.

A node that does not answer at all is given up on after one control timeout, and the agent turn retries the request. A model that is still loading when `request_timeout_secs` has passed fails the request once, without a retry; the serving node keeps loading it, so a request made later finds it ready. The load carries over between the calls: the serving node keeps what a load produced after its call had ended, the loaded model or the load's error, for 30 seconds, and the next call for the same model takes it instead of loading again. A model that nobody asks for within that time is released. It is released earlier when the node opens another model of the same provider, because the new model needs the memory; the next call for the first model then loads it again.

The wait is bounded by the `request_timeout_secs` of the requesting node, counted over all the calls together; the serving node's own `request_timeout_secs` limits each short call, not the wait. For models that load slowly, raise it on the requesting node. A node offers the models it has already downloaded, so a request does not normally wait for a download.

### Peer Discovery Issues

**Symptoms:** Cannot find peers automatically

**Solutions:**
1. Try explicit peer configuration
2. Check mDNS is enabled on network
3. Verify firewall allows multicast
4. Use Kademlia for cross-subnet discovery

### Session Attachment Fails

**Symptoms:** Cannot attach to remote session

**Solutions:**
1. Verify session exists on remote node
2. Check peer has correct permissions
3. Ensure mesh is properly configured
4. Review error logs for details

## Best Practices

### Network Configuration

1. **Use static IPs** for mesh nodes
2. **Configure port forwarding** for NAT environments
3. **Monitor bandwidth** usage
4. **Use dedicated ports** for mesh traffic

### Node Organization

1. **Group by function**: Separate planner and worker nodes
2. **Consider geography**: Place nodes close to users
3. **Plan for redundancy**: Multiple nodes for critical tasks
4. **Document topology**: Keep track of node roles

### Security

1. **Use strong peer IDs**: Generate unique keys
2. **Limit peer access**: Only allow known peers
3. **Monitor connections**: Watch for unauthorized access
4. **Encrypt traffic**: Use TLS where possible

## Examples

### Full Mesh Configuration

```toml
[mesh]
enabled = true
listen = "/ip4/0.0.0.0/tcp/9000"
discovery = "mdns"
auto_fallback = false
request_timeout_secs = 300

[[mesh.peers]]
name = "dev-gpu"
addr = "/ip4/192.168.1.100/tcp/9000"

[[mesh.peers]]
name = "build-server"
addr = "/ip4/192.168.1.101/tcp/9000"

[[remote_agents]]
id = "gpu-coder"
name = "GPU Coder"
description = "Coder on GPU machine"
peer = "dev-gpu"
capabilities = ["gpu"]

[[delegates]]
id = "gpu-coder-delegate"
provider = "anthropic"
model = "claude-sonnet-4"
peer = "dev-gpu"
tools = ["edit", "write_file", "shell"]
```

### Command Line Examples

```bash
# Start as mesh node
cargo run --features remote -- --mesh

# Start with specific address
cargo run --features remote -- --mesh=/ip4/0.0.0.0/tcp/9001

# Start with dashboard and mesh
cargo run --features "dashboard remote" -- --dashboard --mesh

# Connect to specific peer
cargo run --features remote -- --mesh=/ip4/192.168.1.100/tcp/9000
```

## Related Documentation

- [Configuration Guide](configuration.md) - Mesh configuration options
- [Profiles](profiles.md) - Mesh-enabled profiles
- [Delegation](delegation.md) - Remote delegation patterns
- [Examples](examples.md) - Mesh networking examples
- [API Reference](api_reference.md) - Mesh API types and functions

## Event ordering across nodes

Relayed session events keep the host's per-session `session_seq`. The relay fetches durable events it missed from the host when it sees a gap, or when the host's forwarder reports that it fell behind (which also covers a loss at the end of a burst). A `session/prompt` response on an attached node follows the updates relayed for that prompt. All nodes of a mesh must run a version that supports this. See [Event Ordering](event-ordering.md).
