//! Native ACP client for any ACP agent (WebSocket or spawned stdio), with the QueryMT session
//! helpers used by qmacp and MCP bridges.
//!
//! Embedded callers should use [`client::AcpClient::connect_with_events`] to receive
//! compact events through a bounded channel without writing to stdout.

pub mod address;
pub mod argv;
pub mod client;
pub mod config;
pub mod error;
pub mod events;
pub mod listen;
pub mod manifest;
pub mod options;
pub mod output;
pub mod policy;
pub mod responder;
pub mod rpc;
pub mod rules;
pub mod serve;
pub mod session;
pub mod trace;
pub mod transport;
pub mod url;

pub use agent_client_protocol as protocol;
