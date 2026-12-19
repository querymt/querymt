//! A tool that implements none of the optional methods keeps behaving as it
//! did before `after_call` and `restricted_definition` existed.

use super::after_call_cx::AfterCallCx;
use super::context::ToolError;
use super::restricted_cx::RestrictedCx;
use super::tool::Tool;
use super::tool_context::ToolContext;
use crate::session::runtime::RuntimeContext;
use async_trait::async_trait;
use querymt_agent_core::agent_mode::AgentMode;
use querymt_agent_core::events::AgentEventKind;
use querymt_agent_core::stage::{StageError, StageRaiser};
use std::any::{Any, TypeId};
use std::path::Path;

/// Implements only the required methods.
struct PlainTool;

#[async_trait]
impl Tool for PlainTool {
    fn name(&self) -> &str {
        "plain"
    }

    fn definition(&self) -> querymt::chat::Tool {
        querymt::chat::Tool {
            tool_type: "function".to_string(),
            function: querymt::chat::FunctionTool {
                name: "plain".to_string(),
                description: "A tool that overrides nothing optional.".to_string(),
                parameters: serde_json::json!({ "type": "object", "properties": {} }),
                strict: None,
            },
        }
    }

    async fn call(
        &self,
        _args: serde_json::Value,
        _context: &dyn ToolContext,
    ) -> Result<Vec<querymt::chat::ToolResultPart>, ToolError> {
        Ok(Vec::new())
    }
}

struct NoRaiser;

#[async_trait]
impl StageRaiser for NoRaiser {
    async fn raise_erased(
        &self,
        _stage: TypeId,
        name: &'static str,
        _input: Box<dyn Any + Send>,
    ) -> Result<Option<Box<dyn Any + Send>>, StageError> {
        Err(StageError::internal(
            name,
            "no stage is raised in this test",
        ))
    }
}

/// An `AfterCallCx` that fails the test on any write or read of the records.
#[derive(Default)]
struct WatchedCx {
    args: serde_json::Value,
    writes: usize,
}

#[async_trait]
impl AfterCallCx for WatchedCx {
    fn call_id(&self) -> &str {
        "call-1"
    }
    fn session_id(&self) -> &str {
        "s-1"
    }
    fn turn_id(&self) -> &str {
        "t-1"
    }
    fn batch_id(&self) -> &str {
        "b-1"
    }
    fn cycle_id(&self) -> &str {
        "c-1"
    }
    fn cwd(&self) -> Option<&Path> {
        None
    }
    fn model(&self) -> &str {
        "p/m"
    }
    fn permission_mode(&self) -> AgentMode {
        AgentMode::default()
    }
    fn policy(&self) -> querymt_agent_core::TurnPolicy {
        querymt_agent_core::TurnPolicy::UNRESTRICTED
    }
    fn allows_tool(&self, _name: &str) -> bool {
        true
    }
    fn origin(&self) -> querymt_agent_core::OriginId {
        querymt_agent_core::OriginId::of(
            &querymt_agent_core::session::domain_schedule::ScheduleOrigin::Local,
        )
    }
    async fn require_authority(&mut self) -> Result<(), super::after_call_error::AfterCallError> {
        Ok(())
    }
    fn result(&self) -> &[querymt::chat::ToolResultPart] {
        &[]
    }
    fn result_is_error(&self) -> bool {
        false
    }
    fn set_result(&mut self, _content: Vec<querymt::chat::ToolResultPart>, _is_error: bool) {
        self.writes += 1;
    }
    fn stored_args(&self) -> &serde_json::Value {
        &self.args
    }
    fn set_stored_args(&mut self, _args: serde_json::Value) {
        self.writes += 1;
    }
    fn records(&mut self) -> &mut RuntimeContext {
        self.writes += 1;
        panic!("a tool without after_call must not touch the session records")
    }
    async fn emit(&mut self, _kind: AgentEventKind) {
        self.writes += 1;
    }
    fn raiser(&self) -> &dyn StageRaiser {
        &NoRaiser
    }
}

struct Restricted;

impl RestrictedCx for Restricted {
    fn session_id(&self) -> &str {
        "s-1"
    }
    fn cwd(&self) -> Option<&Path> {
        None
    }
}

#[tokio::test]
async fn tool_without_after_call_sets_nothing_off() {
    let mut cx = WatchedCx::default();
    let ticket = PlainTool
        .after_call(&mut cx)
        .await
        .expect("the default after_call succeeds");
    assert!(ticket.is_none(), "no wait is started");
    assert_eq!(cx.writes, 0, "nothing is written, emitted or recorded");
}

#[test]
fn tool_without_a_restricted_definition_is_not_offered() {
    assert!(PlainTool.restricted_definition(&Restricted).is_none());
}
