//! The fixture of the MCP tool-call tests: a runtime with a mock provider, an MCP
//! harness server and one turn. Moved here from `agent/execution/tool_calls.rs`
//! (module `mcp_tool_tests`) in task 9.2 (verbatim, visibility `pub`): the tests
//! that stay there and the one that moved to `acp/relocated_tests/mcp_tool_tests.rs`
//! use one definition.

use crate::agent::execution::turn::{Turn, TurnEnv};
use crate::test_utils::mcp_harness::{HarnessOptions, McpHarness};
use crate::test_utils::{MockLlmProvider, SharedLlmProvider, TestAgent};
use querymt_agent_core::events::EventEnvelope;
use std::time::Duration;
use tokio::sync::broadcast;

pub struct Fixture {
    pub agent: TestAgent,
    pub harness: McpHarness,
    pub exec: TurnEnv,
    pub turn: Turn,
    pub events: broadcast::Receiver<std::sync::Arc<EventEnvelope>>,
}

pub async fn fixture() -> Fixture {
    let agent =
        TestAgent::with_mock_provider(SharedLlmProvider::new(MockLlmProvider::new(), vec![])).await;
    let harness = McpHarness::start(HarnessOptions::default()).await;
    let (exec, turn) = agent.turn_with_mcp(harness.tool_state.clone()).await;
    let events = agent.config.event_sink.fanout().subscribe();
    Fixture {
        agent,
        harness,
        exec,
        turn,
        events,
    }
}

/// Everything published within `window`, in order.
pub async fn collect(
    rx: &mut broadcast::Receiver<std::sync::Arc<EventEnvelope>>,
    window: Duration,
) -> Vec<EventEnvelope> {
    let deadline = tokio::time::Instant::now() + window;
    let mut out = Vec::new();
    while let Ok(received) = tokio::time::timeout_at(deadline, rx.recv()).await {
        match received {
            Ok(envelope) => out.push(std::sync::Arc::unwrap_or_clone(envelope)),
            Err(broadcast::error::RecvError::Lagged(_)) => {}
            Err(broadcast::error::RecvError::Closed) => break,
        }
    }
    out
}
