//! Delegate tool implementation using ToolContext
//!
//! This tool validates delegation parameters and returns immediately.
//! The actual delegation execution is handled asynchronously by the
//! `DelegationOrchestrator` which listens for `DelegationRequested` events.

use async_trait::async_trait;
use querymt::chat::{FunctionTool, Tool, ToolResultPart};
use querymt_agent_core::events::AgentEventKind;
use querymt_agent_services::control::delegation_stages::{PreDelegationRequest, UpdatedDelegation};
use querymt_agent_services::tools::{AfterCallCx, AfterCallError, WaitTicket, Waiter};
use querymt_agent_services::tools::{
    CapabilityRequirement, Tool as ToolTrait, ToolContext, ToolError,
};
use serde_json::{Value, json};

/// The `delegate` tool. It holds the roster of the runtime it belongs to, so
/// its definition always lists the current members and a call validates
/// against the same roster. Only `build_root` registers it.
pub struct DelegateTool {
    roster: std::sync::Arc<crate::roster::AgentRoster>,
    /// True when the runtime has a workspace service: a restricted turn then
    /// does not offer `delegate`.
    workspace_present: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    /// The workspace service of the runtime, which says how the parent
    /// session executes (the default of a delegate's isolation).
    workspace: Option<std::sync::Arc<querymt_agent_services::worktree::WorkspaceService>>,
    /// The waiter of the turn's wait for the delegations this tool starts.
    waiter: std::sync::Arc<dyn Waiter>,
    /// Whether the runtime's delegation service was started. Absent for a
    /// tool that is not part of a root built by `build_root`.
    service_gate: Option<std::sync::Arc<crate::service::ServiceGate>>,
}

impl DelegateTool {
    pub const NAME: &'static str = querymt_agent_config::config::DELEGATE_TOOL_NAME;

    pub(crate) fn new(
        roster: std::sync::Arc<crate::roster::AgentRoster>,
        waiter: std::sync::Arc<dyn Waiter>,
    ) -> Self {
        Self {
            roster,
            workspace_present: None,
            workspace: None,
            waiter,
            service_gate: None,
        }
    }

    /// Tell the tool where to read whether the delegation service runs.
    pub(crate) fn with_service_gate(
        mut self,
        gate: std::sync::Arc<crate::service::ServiceGate>,
    ) -> Self {
        self.service_gate = Some(gate);
        self
    }

    /// Give the tool the runtime's workspace service.
    pub(crate) fn with_workspace_service(
        mut self,
        service: Option<std::sync::Arc<querymt_agent_services::worktree::WorkspaceService>>,
    ) -> Self {
        self.workspace = service;
        self
    }

    /// Tell the tool where to read whether a workspace service exists.
    pub(crate) fn with_workspace_flag(
        mut self,
        flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) -> Self {
        self.workspace_present = Some(flag);
        self
    }

    /// The member list appended to the tool description, in ID order.
    fn member_listing(snapshot: &crate::roster::RosterSnapshot) -> String {
        use std::fmt::Write;

        let mut out = String::from("\n\nAvailable agents:\n");
        for info in snapshot.infos() {
            let _ = write!(out, "- `{}` ({})", info.id, info.name);
            if !info.description.is_empty() {
                let _ = write!(out, ": {}", info.description);
            }
            if !info.capabilities.is_empty() {
                let _ = write!(out, " [capabilities: {}]", info.capabilities.join(", "));
            }
            let _ = writeln!(out, " [default isolation: {}]", info.isolation);
        }
        out
    }
}

#[expect(clippy::too_many_lines, reason = "baseline debt; split, do not copy")]
#[async_trait]
impl ToolTrait for DelegateTool {
    fn name(&self) -> &str {
        Self::NAME
    }

    fn is_read_only(&self) -> bool {
        // Touches session or knowledge state, never the workspace files.
        true
    }

    /// A restricted turn delegates only to members on this host that run
    /// without isolation, and opens no workspace. `None` when a workspace
    /// service exists or no such member is left.
    fn restricted_definition(
        &self,
        _cx: &dyn querymt_agent_services::tools::RestrictedCx,
    ) -> Option<Tool> {
        if self
            .workspace_present
            .as_ref()
            .is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Acquire))
        {
            return None;
        }
        let ids: Vec<_> = self
            .roster
            .snapshot()
            .iter()
            .filter(|member| {
                member.location() == crate::roster::MemberLocation::Local
                    && member.info().isolation
                        != querymt_agent_services::worktree::DelegationIsolation::Isolated
            })
            .map(|member| member.id().to_string())
            .collect();
        if ids.is_empty() {
            return None;
        }
        let mut definition = self.definition();
        definition.function.description =
            "Delegate a model task to another agent on this host without opening a workspace."
                .into();
        definition.function.parameters["properties"]["target_agent_id"]["enum"] =
            serde_json::json!(ids);
        definition.function.parameters["properties"]["isolation"] =
            serde_json::json!({"type": "string", "enum": ["shared"]});
        Some(definition)
    }

    /// Records the delegation the call asked for and hands the turn a ticket
    /// to wait for it. The hook may rewrite the request or block it; the
    /// result discloses the execution workspace the delegate got.
    async fn after_call(
        &self,
        cx: &mut dyn AfterCallCx,
    ) -> Result<Option<WaitTicket>, AfterCallError> {
        use querymt_agent_services::worktree::{DelegationIsolation, ResolvedIsolation};

        if !cx.allows_tool(Self::NAME) {
            return Err(AfterCallError::Other(
                querymt_agent_kernel::error::AgentError::MeshAccessDenied.into(),
            ));
        }
        let args = cx.stored_args().clone();
        let text_arg = |key: &str| {
            args.get(key)
                .and_then(Value::as_str)
                .map(ToString::to_string)
        };
        let target_agent_id = text_arg("target_agent_id").unwrap_or_default();
        let objective = text_arg("objective").unwrap_or_default();
        let context_val = text_arg("context");
        let constraints = text_arg("constraints");
        let expected_output = text_arg("expected_output");
        let isolation = args
            .get("isolation")
            .and_then(Value::as_str)
            .map(|s| s.parse::<DelegationIsolation>())
            .transpose()
            .unwrap_or_default()
            .unwrap_or_default();
        // Read-only for hooks: a hook may block a handoff but never redirect
        // the delegate into another worktree.
        let handoff_from = args
            .get("handoff_from")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(str::to_owned);
        let restricted = cx.policy().restricted;
        if handoff_from.is_some() && restricted {
            cx.set_result(
                vec![ToolResultPart::Text {
                    text: "Delegation blocked: handoff_from is not available in a restricted mesh turn, which always runs delegates in the shared checkout.".to_string(),
                }],
                false,
            );
            return Ok(None);
        }

        cx.require_authority().await?;
        let pre_hook = cx
            .raiser()
            .raise(PreDelegationRequest {
                session_id: cx.session_id().to_string(),
                turn_id: cx.turn_id().to_string(),
                cwd: cx.cwd().map(|path| path.to_path_buf()),
                model: cx.model().to_string(),
                permission_mode:
                    querymt_agent_kernel::extension::hook_stages::permission_mode_label(
                        cx.permission_mode(),
                    )
                    .to_string(),
                tool_use_id: cx.call_id().to_string(),
                target_agent_id: target_agent_id.clone(),
                objective: objective.clone(),
                context: context_val.clone(),
                constraints: constraints.clone(),
                expected_output: expected_output.clone(),
                isolation,
                handoff_from: handoff_from.clone(),
            })
            .await
            .map_err(|error| {
                AfterCallError::Other(querymt_agent_kernel::extension::handler_cause(error))
            })?;
        for notice in pre_hook.notices {
            cx.emit(AgentEventKind::HookNotice {
                event_name: notice.event_name,
                message: notice.message,
                is_error: notice.is_error,
            })
            .await;
        }

        let UpdatedDelegation {
            target_agent_id: updated_target_agent_id,
            objective: updated_objective,
            context: updated_context,
            constraints: updated_constraints,
            expected_output: updated_expected_output,
            isolation: updated_isolation,
        } = pre_hook.updated_delegation.unwrap_or_default();

        let target_agent_id = updated_target_agent_id.unwrap_or(target_agent_id);
        let objective = updated_objective.unwrap_or(objective);
        let mut context_val = updated_context.or(context_val);
        let constraints = updated_constraints.or(constraints);
        let expected_output = updated_expected_output.or(expected_output);
        let requested_isolation = if restricted {
            DelegationIsolation::Shared
        } else if handoff_from.is_some() {
            // A handoff always continues an isolated worktree, whatever a hook
            // or the member's configured default would otherwise choose.
            DelegationIsolation::Isolated
        } else {
            updated_isolation.unwrap_or(isolation)
        };

        if !pre_hook.additional_contexts.is_empty() {
            let extra_context = pre_hook.additional_contexts.join("\n\n");
            context_val = Some(match context_val {
                Some(existing) if !existing.is_empty() => {
                    format!("{}\n\n{}", existing, extra_context)
                }
                _ => extra_context,
            });
        }

        if pre_hook.should_block {
            let reason = pre_hook
                .block_reason
                .unwrap_or_else(|| "delegation blocked by hook".to_string());
            cx.set_result(
                vec![ToolResultPart::Text {
                    text: format!("Delegation blocked by hook: {}", reason),
                }],
                false,
            );
            return Ok(None);
        }

        // Resolve the delegation isolation policy (design decision 2): an
        // explicit request wins; an inherited request follows the parent's
        // execution mode. The resolved policy is persisted with the request
        // and disclosed to the caller.
        let parent_mode = match &self.workspace {
            Some(service) => service
                .session_execution_mode(cx.session_id())
                .await
                .map_err(|err| {
                    AfterCallError::Other(anyhow::anyhow!(
                        "cannot resolve delegation workspace policy: {err}"
                    ))
                })?,
            None => querymt_agent_services::worktree::ExecutionMode::Local,
        };
        let configured_isolation = self
            .roster
            .snapshot()
            .get(&target_agent_id)
            .map(|member| member.info().isolation)
            .unwrap_or_default();
        let (resolved_isolation, isolation_source) =
            querymt_agent_services::worktree::resolve_delegation_policy(
                parent_mode,
                requested_isolation,
                configured_isolation,
            );

        cx.set_stored_args(json!({
            "target_agent_id": target_agent_id,
            "objective": objective,
            "context": context_val,
            "constraints": constraints,
            "expected_output": expected_output,
            "isolation": match resolved_isolation {
                ResolvedIsolation::Shared => "shared",
                ResolvedIsolation::Isolated => "isolated",
            },
            "isolation_source": isolation_source.label(),
            "handoff_from": handoff_from,
        }));

        // Disclose the resolved execution mode: shared execution is never
        // presented as isolated and explicit overrides are visible.
        let mut content = cx.result().to_vec();
        if let Some(source_delegation) = handoff_from.as_deref() {
            content.push(ToolResultPart::Text {
                text: format!(
                    "Execution workspace (handoff): runs in the existing worktree of delegation {source_delegation} (not a new or shared checkout); ownership moves to the new delegate and the previous owner becomes read-only."
                ),
            });
        } else {
            content.push(ToolResultPart::Text {
                text: format!(
                    "Execution workspace ({} policy): {}.",
                    isolation_source.label(),
                    match resolved_isolation {
                        ResolvedIsolation::Isolated => {
                            "isolated (private Git worktree checkout seeded from this session's current code state)"
                        }
                        ResolvedIsolation::Shared => {
                            "shared (this session's checkout; an explicit shared override is disclosed as shared, never isolated)"
                        }
                    }
                ),
            });
        }
        let is_error = cx.result_is_error();
        cx.set_result(content, is_error);

        cx.require_authority().await?;
        let origin = cx.origin().stored();
        if let Ok(delegation) = cx
            .records()
            .record_delegation(
                target_agent_id.clone(),
                objective.clone(),
                context_val.clone(),
                constraints,
                expected_output,
                match resolved_isolation {
                    ResolvedIsolation::Isolated => DelegationIsolation::Isolated,
                    ResolvedIsolation::Shared => DelegationIsolation::Shared,
                },
                origin,
            )
            .await
        {
            let tool_call_id = Some(cx.call_id().to_string());
            let batch_id = Some(cx.batch_id().to_string());
            let cycle_id = Some(cx.cycle_id().to_string());
            let id = delegation.public_id.clone();
            cx.emit(AgentEventKind::DelegationRequested {
                delegation,
                tool_call_id,
                batch_id,
                cycle_id,
                handoff_from: handoff_from.clone(),
            })
            .await;
            return Ok(Some(WaitTicket {
                id,
                waiter: self.waiter.clone(),
            }));
        }
        Ok(None)
    }

    fn definition(&self) -> Tool {
        let snapshot = self.roster.snapshot();
        let mut description = "Delegate a task to another specialized agent.".to_string();
        let mut target = json!({
            "type": "string",
            "description": "The ID of the agent to delegate to."
        });
        if !snapshot.is_empty() {
            description.push_str(&Self::member_listing(&snapshot));
            target["enum"] = Value::Array(
                snapshot
                    .iter()
                    .map(|member| Value::String(member.id().to_string()))
                    .collect(),
            );
        }
        Tool {
            tool_type: "function".to_string(),
            function: FunctionTool {
                name: Self::NAME.to_string(),
                description,
                parameters: json!({
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "target_agent_id": target,
                        "objective": {
                            "type": "string",
                            "description": "The goal of the delegation."
                        },
                        "context": {
                            "type": "string",
                            "description": "Additional context for the task."
                        },
                        "constraints": {
                            "type": "string",
                            "description": "Constraints or boundaries for the task."
                        },
                        "expected_output": {
                            "type": "string",
                            "description": "What the delegated agent is expected to produce."
                        },
                        "isolation": {
                            "type": "string",
                            "enum": ["inherit", "isolated", "shared"],
                            "description": "Execution workspace for this delegate. Precedence: an explicit 'isolated'/'shared' here wins; otherwise the target agent's configured isolation applies (listed per agent under Available Agents); otherwise it follows the parent session (isolated parents isolate every delegate, local parents share their checkout). 'inherit' (default) means 'use the configured/parent policy'. 'isolated' is a private Git worktree seeded from the parent's current code state; its result is integrated with accept_delegation_result, never by delegating a patch/merge task. 'shared' shares the parent's checkout and is disclosed as shared execution. The resolved policy is reported in the tool result."
                        },
                        "handoff_from": {
                            "type": "string",
                            "description": "Optional. The id of an earlier isolated delegation of this session. The new delegate then runs in that delegation's existing worktree (with its edits present) instead of a new checkout: ownership of the worktree moves to the new delegate and the previous owner becomes read-only. Use it to have a reviewer inspect and fix a coder's work, or to run another round on it. The previous delegation must have finished, and a worktree stays named by the delegation that created it, so pass that same id for every round and to accept_delegation_result. Cannot be combined with isolation 'shared'."
                        }
                    },
                    "required": ["target_agent_id", "objective"]
                }),
                strict: None,
            },
        }
    }

    fn required_capabilities(&self) -> &'static [CapabilityRequirement] {
        &[]
    }

    async fn call(
        &self,
        args: Value,
        context: &dyn ToolContext,
    ) -> Result<Vec<ToolResultPart>, ToolError> {
        // Extract and validate arguments
        let target_id = args["target_agent_id"]
            .as_str()
            .ok_or_else(|| ToolError::InvalidRequest("Missing target_agent_id".into()))?;

        let objective = args["objective"]
            .as_str()
            .ok_or_else(|| ToolError::InvalidRequest("Missing objective".into()))?;

        // Fail fast on unknown isolation values so invalid requests never
        // reach the orchestrator with a silently misresolved policy.
        if let Some(raw) = args.get("isolation") {
            let value = raw
                .as_str()
                .ok_or_else(|| ToolError::InvalidRequest("isolation must be a string".into()))?;
            if value
                .parse::<querymt_agent_services::worktree::DelegationIsolation>()
                .is_err()
            {
                return Err(ToolError::InvalidRequest(format!(
                    "Unknown isolation '{}': expected one of inherit, isolated, shared",
                    value
                )));
            }
        }

        // A handoff always runs in an isolated worktree, so it cannot be
        // combined with an explicit shared checkout.
        if let Some(raw) = args.get("handoff_from").filter(|raw| !raw.is_null()) {
            let handoff = raw
                .as_str()
                .ok_or_else(|| ToolError::InvalidRequest("handoff_from must be a string".into()))?;
            if handoff.trim().is_empty() {
                return Err(ToolError::InvalidRequest(
                    "handoff_from must not be empty".into(),
                ));
            }
            if args.get("isolation").and_then(Value::as_str) == Some("shared") {
                return Err(ToolError::InvalidRequest(
                    "handoff_from runs the delegate in an existing isolated worktree and cannot be combined with isolation 'shared'"
                        .into(),
                ));
            }
        }

        // Validate the target exists and check capability requirements.
        let snapshot = self.roster.snapshot();
        let target_info = snapshot
            .get(target_id)
            .map(|member| member.info())
            .ok_or_else(|| ToolError::InvalidRequest(format!("Unknown agent: '{}'.", target_id)))?;

        if target_info
            .required_capabilities
            .contains(&CapabilityRequirement::Filesystem)
            && context.cwd().is_none()
        {
            return Err(ToolError::InvalidRequest(format!(
                "Cannot delegate to '{}': agent requires filesystem access but no working directory is set",
                target_id
            )));
        }

        // The service listens for the request. A root whose extensions were
        // never started has none: the request would wait for an outcome that
        // cannot come, so the call fails and says why.
        if let Some(gate) = &self.service_gate
            && !gate.is_started()
        {
            return Err(ToolError::InvalidRequest(format!(
                "Cannot delegate to '{target_id}': the delegation service of this runtime is not running because its extensions were never started (start_extensions)"
            )));
        }

        // Return immediately - the actual delegation will be handled asynchronously
        // by the DelegationOrchestrator when it receives the DelegationRequested event
        // (emitted by the agent after this tool call completes)
        Ok(vec![ToolResultPart::text(format!(
            "Delegation to agent '{}' has been queued.\n\
             Objective: {}\n\n\
             The task will be executed asynchronously. \
             You will receive results when the delegation completes.",
            target_id, objective
        ))])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::roster::{MemberOrigin, test_member, test_roster};
    use std::path::Path;

    struct TestContext;

    #[async_trait]
    impl ToolContext for TestContext {
        fn session_id(&self) -> &str {
            "sess-test"
        }

        fn cwd(&self) -> Option<&Path> {
            None
        }

        async fn record_progress(
            &self,
            _kind: &str,
            _content: String,
            _metadata: Option<serde_json::Value>,
        ) -> Result<String, ToolError> {
            Ok(String::new())
        }
    }

    fn args_json(isolation: Option<&str>) -> Value {
        let mut value = serde_json::json!({
            "target_agent_id": "coder",
            "objective": "do the thing",
        });
        if let Some(isolation) = isolation {
            value["isolation"] = Value::String(isolation.to_string());
        }
        value
    }

    async fn tool_with(ids: &[&str]) -> (DelegateTool, tempfile::TempDir) {
        let (roster, dir) = test_roster().await;
        for id in ids {
            roster.add(test_member(id, MemberOrigin::Config)).unwrap();
        }
        (DelegateTool::new(roster, no_waiter()), dir)
    }

    /// A waiter for tools whose `after_call` is not under test.
    fn no_waiter() -> std::sync::Arc<dyn Waiter> {
        struct Unused;
        impl Waiter for Unused {
            fn open(
                &self,
                _session_id: &str,
                _ids: Vec<String>,
            ) -> Box<dyn querymt_agent_services::tools::WaitSet> {
                unreachable!("these tests do not wait")
            }
        }
        std::sync::Arc::new(Unused)
    }

    #[tokio::test]
    async fn unknown_isolation_value_is_rejected() {
        let (tool, _dir) = tool_with(&[]).await;
        let err = tool
            .call(args_json(Some("sandboxed")), &TestContext)
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("inherit, isolated, shared"),
            "error: {err}"
        );
    }

    #[tokio::test]
    async fn known_isolation_values_pass_validation() {
        let (tool, _dir) = tool_with(&["coder"]).await;
        for isolation in ["inherit", "isolated", "shared"] {
            let result = tool
                .call(args_json(Some(isolation)), &TestContext)
                .await
                .unwrap_or_else(|err| panic!("isolation '{isolation}' should parse: {err}"));
            assert!(!result.is_empty());
        }
        tool.call(args_json(None), &TestContext).await.unwrap();
    }

    #[tokio::test]
    async fn shared_isolation_with_handoff() {
        let (tool, _dir) = tool_with(&["coder"]).await;
        let mut args = args_json(Some("shared"));
        args["handoff_from"] = Value::String("del-1".into());
        let err = tool.call(args, &TestContext).await.unwrap_err();
        assert!(matches!(err, ToolError::InvalidRequest(_)), "{err}");
        assert!(err.to_string().contains("cannot be combined"), "{err}");

        for isolation in [None, Some("inherit"), Some("isolated")] {
            let mut args = args_json(isolation);
            args["handoff_from"] = Value::String("del-1".into());
            tool.call(args, &TestContext)
                .await
                .unwrap_or_else(|err| panic!("isolation {isolation:?} should pass: {err}"));
        }
    }

    #[tokio::test]
    async fn handoff_from_must_be_a_non_empty_string() {
        let (tool, _dir) = tool_with(&["coder"]).await;
        for bad in [serde_json::json!(7), serde_json::json!("  ")] {
            let mut args = args_json(None);
            args["handoff_from"] = bad;
            let err = tool.call(args, &TestContext).await.unwrap_err();
            assert!(err.to_string().contains("handoff_from"), "{err}");
        }
    }

    #[tokio::test]
    async fn schema_exposes_handoff_from_as_a_string() {
        let (tool, _dir) = tool_with(&[]).await;
        let parameters = tool.definition().function.parameters;
        assert_eq!(parameters["properties"]["handoff_from"]["type"], "string");
        let required = parameters["required"].as_array().unwrap();
        assert!(!required.iter().any(|name| name == "handoff_from"));
    }

    #[tokio::test]
    async fn unknown_agent_is_rejected() {
        let (tool, _dir) = tool_with(&["writer"]).await;
        let err = tool.call(args_json(None), &TestContext).await.unwrap_err();
        assert!(err.to_string().contains("Unknown agent: 'coder'"), "{err}");
    }

    #[tokio::test]
    async fn schema_exposes_isolation_enum() {
        let (tool, _dir) = tool_with(&[]).await;
        let parameters = tool.definition().function.parameters;
        assert_eq!(
            parameters["properties"]["isolation"]["enum"],
            serde_json::json!(["inherit", "isolated", "shared"])
        );
        assert!(parameters["properties"]["target_agent_id"]["enum"].is_null());
    }

    #[tokio::test]
    async fn delegate_tool_lists_members_ordered_by_id() {
        let (tool, _dir) = tool_with(&["writer", "coder"]).await;
        let definition = tool.definition().function;
        assert_eq!(
            definition.parameters["properties"]["target_agent_id"]["enum"],
            serde_json::json!(["coder", "writer"])
        );
        let coder = definition
            .description
            .find("`coder`")
            .expect("coder listed");
        let writer = definition
            .description
            .find("`writer`")
            .expect("writer listed");
        assert!(coder < writer, "{}", definition.description);
        assert!(definition.description.contains("coder description"));
        assert!(
            definition
                .description
                .contains("default isolation: inherit")
        );
    }

    #[tokio::test]
    async fn unchanged_roster_keeps_the_tool_definition_unchanged() {
        let (roster, _dir) = test_roster().await;
        roster
            .add(test_member("coder", MemberOrigin::Config))
            .unwrap();
        let tool = DelegateTool::new(roster.clone(), no_waiter());
        let first = serde_json::to_string(&tool.definition()).unwrap();
        let second = serde_json::to_string(&tool.definition()).unwrap();
        assert_eq!(first, second);
        roster
            .add(test_member("reviewer", MemberOrigin::Runtime))
            .unwrap();
        let third = serde_json::to_string(&tool.definition()).unwrap();
        assert_ne!(first, third);
        assert!(third.contains("reviewer"));
    }
}
