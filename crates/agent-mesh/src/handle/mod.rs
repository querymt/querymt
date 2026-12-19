//! The mesh's methods on the runtime handle: extension traits of
//! `AgentRuntime` (design D2, task 6.3).

pub mod ext_mesh;
pub mod ext_remote;
pub mod remote_connect;
pub mod remote_history;
pub mod remote_mesh;
pub mod remote_nodes;
pub mod remote_session_load;
pub mod remote_sessions;

// What the files of this module take from the handle's namespace.
use anyhow::Result;
use querymt_agent_core::protocol::{
    Error, ExtNotification, ExtRequest, ExtResponse, LoadSessionResponse, ResumeSessionResponse,
    SessionConfigOption,
};
use querymt_agent_kernel::agent::AgentRuntime;
pub(crate) use querymt_agent_kernel::agent::handle::utils;
use querymt_agent_kernel::extension::SessionEndpoint;
use std::sync::Arc;
use std::sync::atomic::Ordering;

// What the tests of this module's files take through `use super::*`.
#[cfg(test)]
#[expect(
    clippy::allow_attributes,
    clippy::useless_attribute,
    reason = "fires in some build configs only"
)]
#[allow(unused_imports, reason = "unused in some build configs")]
use querymt_agent_core::events::AgentEventKind;
