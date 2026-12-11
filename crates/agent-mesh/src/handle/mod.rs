//! The mesh's methods on the runtime handle: extension traits of
//! `LocalAgentHandle` (design D2, task 6.3).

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
use querymt_agent_runtime::acp::protocol::{
    Error, ExtNotification, ExtRequest, ExtResponse, LoadSessionResponse, ResumeSessionResponse,
    SessionConfigOption,
};
use querymt_agent_runtime::agent::LocalAgentHandle;
pub(crate) use querymt_agent_runtime::agent::handle::utils;
use querymt_agent_runtime::extension::SessionEndpoint;
use std::sync::Arc;
use std::sync::atomic::Ordering;

// What the tests of this module's files take through `use super::*`.
#[cfg(test)]
#[allow(unused_imports)]
use querymt_agent_core::events::AgentEventKind;
