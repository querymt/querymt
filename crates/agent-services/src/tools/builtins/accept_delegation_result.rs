//! Explicit acceptance of a delegate's retained workspace result.
//!
//! The model only decides *whether* to accept a reviewed result. Applying it
//! is a deterministic runtime operation
//! ([`WorkspaceService::accept_delegation_result`]): the model supplies two
//! identifiers and never a path, a command or a commit message.

use crate::tools::{
    CapabilityRequirement, FileAccess, Tool as ToolTrait, ToolContext, ToolError,
    ToolExecutionClass,
};
use crate::worktree::{
    AcceptRequest, IntegrationOutcome, OwnerHostSlot, RetireOutcome, WorkspaceService, WorktreeOps,
};
use async_trait::async_trait;
use querymt::chat::{FunctionTool, Tool, ToolResultPart};
use querymt_agent_core::config::workspace::AfterAccept;
use serde_json::{Value, json};
use std::path::Path;
use std::sync::Arc;

pub struct AcceptDelegationResultTool;

impl Default for AcceptDelegationResultTool {
    fn default() -> Self {
        Self::new()
    }
}

impl AcceptDelegationResultTool {
    pub fn new() -> Self {
        Self
    }
}

fn describe(outcome: &IntegrationOutcome) -> (String, bool) {
    match outcome {
        IntegrationOutcome::Integrated(done) => {
            let paths = done
                .changed_paths
                .iter()
                .map(|p| format!("  {} ({})", p.path, p.kind))
                .collect::<Vec<_>>()
                .join("\n");
            (
                format!(
                    "Integrated: commit {} was created on branch `{}` (parent {}). The \
                     repository's pre-commit, prepare-commit-msg and commit-msg hooks ran \
                     natively and could not be bypassed.\nChanged paths:\n{paths}",
                    done.commit, done.branch, done.parent
                ),
                false,
            )
        }
        IntegrationOutcome::AlreadyIntegrated { commit } => (
            format!("Already integrated earlier as commit {commit}; nothing was changed."),
            false,
        ),
        IntegrationOutcome::NoChanges => (
            "Nothing to integrate: the current branch already contains this result's whole \
             delta, or the delegate made no changes. Nothing was changed."
                .to_string(),
            true,
        ),
        IntegrationOutcome::Conflicted { paths } => (
            format!(
                "Conflict: the result overlaps edits already on the current branch in: {}. \
                 Nothing was changed. Resolve by delegating a new task based on the current \
                 state that re-does the conflicting part; do not patch the checkout by hand.",
                paths.join(", ")
            ),
            true,
        ),
        IntegrationOutcome::Refused(refusal) => {
            let paths = if refusal.paths.is_empty() {
                String::new()
            } else {
                format!(" Paths: {}.", refusal.paths.join(", "))
            };
            // A hook that staged outside the delta keeps its own changes in
            // place; everything QueryMT wrote was still rolled back.
            let closing = if refusal.code == "hook_changed_paths_outside_delta" {
                "Nothing was committed and QueryMT's own file changes were rolled back; the \
                 hook's staging of the listed paths is left for you to inspect."
            } else {
                "Nothing was changed."
            };
            (
                format!(
                    "Refused ({}): {}{paths} {closing}",
                    refusal.code, refusal.message
                ),
                true,
            )
        }
    }
}

#[async_trait]
impl ToolTrait for AcceptDelegationResultTool {
    fn name(&self) -> &str {
        "accept_delegation_result"
    }

    fn definition(&self) -> Tool {
        Tool {
            tool_type: "function".to_string(),
            function: FunctionTool {
                name: "accept_delegation_result".to_string(),
                description: "Accept a reviewed result of an isolated delegate and integrate it \
                    into this session's checkout. QueryMT applies exactly the delegate's \
                    baseline-relative change as one commit on the checkout's current branch. \
                    The repository's pre-commit, prepare-commit-msg and commit-msg hooks run \
                    natively (there is no way to skip them) and a failing hook rejects the \
                    acceptance and restores the files. Commit signing is not supported. It \
                    refuses (changing nothing) when the touched paths carry local changes, and \
                    reports a conflict when an earlier integrated result overlaps. Use this instead of delegating work to \
                    apply a patch or merge a branch. Review the result first (the delegation \
                    summary lists the result commit and changed paths)."
                    .to_string(),
                parameters: json!({
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "delegation_id": {
                            "type": "string",
                            "description": "The delegation id reported in the delegation result."
                        },
                        "result_commit": {
                            "type": "string",
                            "description": "The result commit you reviewed, as reported in the delegation summary (full id or at least 7 hex digits). Pins acceptance to exactly what was reviewed."
                        }
                    },
                    "required": ["delegation_id", "result_commit"]
                }),
                strict: None,
            },
        }
    }

    fn default_approval(&self) -> querymt_agent_core::config::approval::ApprovalNeed {
        // Integration rewrites tracked files and advances the branch, so it
        // asks once per session ("Allow for this session" is offered).
        // `permissions.always_ask` makes it ask on every call instead.
        querymt_agent_core::config::approval::ApprovalNeed::Session
    }

    fn required_capabilities(&self) -> &'static [CapabilityRequirement] {
        &[CapabilityRequirement::Filesystem]
    }

    fn execution_class(&self) -> ToolExecutionClass {
        ToolExecutionClass::SerialStateful
    }

    fn file_access(&self, _args: &Value, _cwd: Option<&Path>) -> FileAccess {
        // Rewrites tracked files and moves the branch.
        FileAccess::Any
    }

    async fn call(
        &self,
        args: Value,
        context: &dyn ToolContext,
    ) -> Result<Vec<ToolResultPart>, ToolError> {
        let delegation_id = args["delegation_id"]
            .as_str()
            .ok_or_else(|| ToolError::InvalidRequest("Missing delegation_id".into()))?;
        let result_commit = args["result_commit"]
            .as_str()
            .ok_or_else(|| ToolError::InvalidRequest("Missing result_commit".into()))?;
        let cwd = context.cwd().ok_or_else(|| {
            ToolError::InvalidRequest("no working directory is set for this session".into())
        })?;
        let service = context
            .extensions()
            .get::<Arc<WorkspaceService>>()
            .cloned()
            .ok_or_else(|| {
                ToolError::InvalidRequest(
                "managed worktree workspaces are not enabled; delegates did not work in isolated \
                 checkouts, so there is nothing to integrate"
                    .into(),
            )
            })?;
        let store = context
            .session_store()
            .ok_or_else(|| ToolError::SessionError("session store is unavailable".into()))?;

        let delegation = store
            .get_delegation(delegation_id)
            .await
            .map_err(|e| ToolError::SessionError(e.to_string()))?
            .ok_or_else(|| {
                ToolError::InvalidRequest(format!("Unknown delegation '{delegation_id}'"))
            })?;

        // After a delegation by handoff the worktree keeps this delegation's
        // name, but the result was produced by a later run in it: judge that
        // run's status, so a completed reviewer's result is acceptable even
        // when the coder that created the worktree failed.
        let run_status = match service
            .result_publisher(delegation_id, result_commit)
            .await
            .map_err(|e| ToolError::Other(anyhow::anyhow!("integration failed: {e}")))?
        {
            Some(publisher) if publisher != delegation_id => store
                .get_delegation(&publisher)
                .await
                .map_err(|e| ToolError::SessionError(e.to_string()))?
                .map_or(delegation.status, |run| run.status),
            _ => delegation.status,
        };

        // Serialize on the session's checkout gate; the service falls back
        // to the checkout-keyed gate when the context provides none.
        let gate = context.checkout_mutation_gate();
        let outcome = service
            .accept_delegation_result(&AcceptRequest {
                delegation_id,
                result_commit,
                requesting_session_id: context.session_id(),
                target_cwd: cwd,
                objective: &delegation.objective,
                delegation_status: run_status,
                mutation_gate: gate.as_deref(),
            })
            .await
            .map_err(|e| ToolError::Other(anyhow::anyhow!("integration failed: {e}")))?;

        let (text, needs_attention) = describe(&outcome);
        let text = if needs_attention {
            format!("ACTION NEEDED: {text}")
        } else {
            text
        };
        // Once the result is on the branch, the worktree has no more work:
        // retire it as `[agent.workspace] after_accept` configures.
        let commit = match &outcome {
            IntegrationOutcome::Integrated(done) => Some(done.commit.as_str()),
            IntegrationOutcome::AlreadyIntegrated { commit } => Some(commit.as_str()),
            _ => None,
        };
        let owner = context
            .extensions()
            .get::<Arc<OwnerHostSlot>>()
            .and_then(|slot| slot.host());
        let retired = match (commit, owner) {
            (None, _) => RetireOutcome::Kept,
            (Some(commit), Some(host)) => {
                WorktreeOps::new(service.clone())
                    .retire_accepted(&*host, delegation_id, commit, Some(context.session_id()))
                    .await
            }
            // The session layer is needed to stop the worktree's session.
            (Some(_), None) => without_owner(service.after_accept(), delegation_id),
        };
        let text = match retired {
            RetireOutcome::Kept | RetireOutcome::AlreadyRetired => text,
            retired => format!("{text}\n{retired}"),
        };
        Ok(vec![ToolResultPart::text(text)])
    }
}

/// The answer when no owner host is reachable (a runtime without the
/// worktree extension, or one whose slot was never filled): a worktree is
/// kept as it is, unless `after_accept` asks for it to be retired, which
/// needs the session layer to stop the worktree's session.
fn without_owner(after_accept: AfterAccept, delegation_id: &str) -> RetireOutcome {
    if after_accept == AfterAccept::Keep {
        return RetireOutcome::Kept;
    }
    // Only a runtime that has an owner host (a root and a member with the
    // worktree extension do) can retire worktrees.
    log::warn!(
        "after_accept = {after_accept:?} skipped for delegation {delegation_id}: \
         no owner host is bound to this runtime"
    );
    RetireOutcome::Refused {
        archived: false,
        reason: "this runtime cannot stop the worktree's session".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::worktree::Refusal;

    /// A tool whose feature is not composed answers as it did when its
    /// getters returned `None`: without a workspace service the tool says
    /// worktrees are not enabled; without an owner, `after_accept = "keep"`
    /// keeps the worktree and any other value refuses with the text that
    /// names the missing session layer.
    #[tokio::test]
    async fn tool_of_an_absent_feature_answers_as_without_its_getter() {
        let cwd = std::env::temp_dir();
        let context =
            crate::tools::context_impl::AgentToolContext::basic("session".to_string(), Some(cwd));
        assert!(context.extensions().is_empty());
        let error = AcceptDelegationResultTool::new()
            .call(
                json!({"delegation_id": "d", "result_commit": "c"}),
                &context,
            )
            .await
            .expect_err("no workspace service is composed");
        assert_eq!(
            error.to_string(),
            ToolError::InvalidRequest(
                "managed worktree workspaces are not enabled; delegates did not work in isolated \
                 checkouts, so there is nothing to integrate"
                    .into()
            )
            .to_string()
        );

        assert!(matches!(
            without_owner(AfterAccept::Keep, "d"),
            RetireOutcome::Kept
        ));
        for after_accept in [AfterAccept::Archive, AfterAccept::Remove] {
            match without_owner(after_accept, "d") {
                RetireOutcome::Refused { archived, reason } => {
                    assert!(!archived);
                    assert_eq!(reason, "this runtime cannot stop the worktree's session");
                }
                other => panic!("{other:?}"),
            }
        }
    }

    #[test]
    fn schema_requires_both_identifiers_and_no_paths() {
        let definition = AcceptDelegationResultTool::new().definition();
        let params = definition.function.parameters;
        assert_eq!(
            params["required"],
            json!(["delegation_id", "result_commit"])
        );
        assert_eq!(params["properties"].as_object().unwrap().len(), 2);
    }

    #[test]
    fn refusals_state_that_nothing_changed() {
        let (text, attention) = describe(&IntegrationOutcome::Refused(Refusal {
            code: "touches_local_changes",
            message: "blocked".into(),
            paths: vec!["a.txt".into()],
        }));
        assert!(attention);
        assert!(text.contains("touches_local_changes") && text.contains("a.txt"));
        assert!(text.contains("Nothing was changed"));
    }
}
