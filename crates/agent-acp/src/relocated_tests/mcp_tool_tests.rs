//! The MCP tool error outcome as a client sees it. The test moved here from
//! `agent/execution/tool_calls.rs` (module `mcp_tool_tests`) in task 9.2: it names
//! the ACP replay translation. The fixture is `test_utils::mcp_tool_rig`.

use querymt_agent_runtime::acp::protocol::{SessionUpdate, ToolCallStatus};
use querymt_agent_runtime::agent::execution::tool_calls::execute_tool_call;
use querymt_agent_runtime::test_utils::mcp_tool_rig::*;
use querymt_agent_runtime::test_utils::mock_tool_call;
use querymt_agent_core::events::AgentEventKind;
use std::time::Duration;

#[tokio::test]
async fn is_error_result_is_a_failed_tool_call_with_server_text() {
    let mut f = fixture().await;
    let call = mock_tool_call("c1", "error", "{}");

    let result = execute_tool_call(&f.agent.config, &call, &f.exec, &f.turn)
        .await
        .unwrap();

    assert!(
        result.is_error && result.execution_is_error,
        "outcome is `error`"
    );
    let texts: Vec<_> = result.content.iter().filter_map(|b| b.as_text()).collect();
    assert_eq!(texts, ["quota exceeded"], "server text is used verbatim");

    let events = collect(&mut f.events, Duration::from_millis(300)).await;
    let end = events
        .iter()
        .find(|e| matches!(e.kind(), AgentEventKind::ToolCallEnd { .. }))
        .expect("ToolCallEnd emitted");
    assert!(matches!(
        end.kind(),
        AgentEventKind::ToolCallEnd { is_error: true, result, .. } if result == "quota exceeded"
    ));
    let Some(SessionUpdate::ToolCallUpdate(update)) =
        crate::shared::translate_replay_event_to_update(end)
    else {
        panic!("expected tool call update");
    };
    assert_eq!(update.fields.status, Some(ToolCallStatus::Failed));
}
