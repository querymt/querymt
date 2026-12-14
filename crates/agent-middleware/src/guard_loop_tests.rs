//! The parallel-edit guard through the real loop (moved with `ParallelEditGuard` from
//! the kernel's `agent/execution_tests.rs`, task 8.8; names and assertions are unchanged).
//! The harness is the kernel's gated fixture module `turn_harness_tests`. `PathTool`,
//! `path_tool`, `pre_tool_hooks`, `rewrites_input`, `redirect_hook`,
//! `expect_tool_batch_then_done` and `edit_args` are copies of the kernel test helpers of
//! the same names, which stay there for other kernel tests.

mod tests {
    use std::sync::{Arc, Mutex as StdMutex};
    use std::time::Duration;

    use async_trait::async_trait;
    use mockall::Sequence;
    use querymt::chat::{FunctionTool, Tool, ToolResultPart};
    use serde_json::json;
    use tempfile::TempDir;

    use querymt_agent_runtime::agent::execution::CycleOutcome;
    use querymt_agent_runtime::agent::execution::turn_harness_tests::{
        TestHarness, stored_tool_results,
    };
    use querymt_agent_runtime::extension::hook_stages::{
        PreToolPermissionDecision, PreToolUseRequest, PreToolUseResult,
    };
    use querymt_agent_runtime::extension::scripted_stage_tests::{
        Scripted, Stages, state_owner_rules_and_workspace_changes,
    };
    use querymt_agent_runtime::test_utils::{MockChatResponse, mock_querymt_tool_call};
    use querymt_agent_runtime::tools::{
        Tool as AgentTool, ToolContext, ToolError, ToolExecutionClass,
    };

    /// Test tool whose declared write target is the `path` argument it is given
    /// *after* preparation, so hooks can redirect it. Optionally creates a marker
    /// file and/or cancels the run when it starts.
    struct PathTool {
        name: &'static str,
        class: ToolExecutionClass,
        delay_ms: u64,
        log: Arc<StdMutex<Vec<String>>>,
        /// Arguments of every invocation, in order.
        seen_args: Arc<StdMutex<Vec<serde_json::Value>>>,
        create_marker: Option<std::path::PathBuf>,
        cancel_on_start: bool,
    }

    #[async_trait]
    impl AgentTool for PathTool {
        fn name(&self) -> &str {
            self.name
        }

        fn definition(&self) -> Tool {
            Tool {
                tool_type: "function".to_string(),
                function: FunctionTool {
                    name: self.name.to_string(),
                    description: "path test tool".to_string(),
                    parameters: json!({
                        "type": "object",
                        "properties": {"path": {"type": "string"}}
                    }),
                    strict: None,
                },
            }
        }

        fn execution_class(&self) -> ToolExecutionClass {
            self.class
        }

        fn file_access(
            &self,
            args: &serde_json::Value,
            _cwd: Option<&std::path::Path>,
        ) -> querymt_agent_runtime::tools::FileAccess {
            match args.get("path").and_then(|path| path.as_str()) {
                Some(path) => {
                    querymt_agent_runtime::tools::FileAccess::writes([std::path::PathBuf::from(
                        path,
                    )])
                }
                None => querymt_agent_runtime::tools::FileAccess::None,
            }
        }

        async fn call(
            &self,
            args: serde_json::Value,
            context: &dyn ToolContext,
        ) -> Result<Vec<ToolResultPart>, ToolError> {
            self.seen_args.lock().unwrap().push(args);
            self.log
                .lock()
                .unwrap()
                .push(format!("start:{}", self.name));
            if let Some(marker) = &self.create_marker {
                std::fs::write(marker, "x").unwrap();
            }
            if self.cancel_on_start {
                context.cancellation_token().cancel();
            }
            if self.delay_ms > 0 {
                tokio::time::sleep(Duration::from_millis(self.delay_ms)).await;
            }
            self.log.lock().unwrap().push(format!("end:{}", self.name));
            Ok(vec![ToolResultPart::text("ok")])
        }
    }

    fn path_tool(
        name: &'static str,
        class: ToolExecutionClass,
        delay_ms: u64,
        log: &Arc<StdMutex<Vec<String>>>,
    ) -> PathTool {
        PathTool {
            name,
            class,
            delay_ms,
            log: log.clone(),
            seen_args: Arc::new(StdMutex::new(Vec::new())),
            create_marker: None,
            cancel_on_start: false,
        }
    }

    /// What a scripted `pre_tool_use` handler answers for one tool.
    type PreToolAnswer = Arc<dyn Fn(&PreToolUseRequest) -> PreToolUseResult + Send + Sync>;

    /// `pre_tool_use` handler answering per tool: `(tool name, answer)`. A call
    /// of another tool gets the stage's default outcome.
    fn pre_tool_hooks(entries: &[(&str, PreToolAnswer)]) -> Stages {
        let entries: Vec<(String, PreToolAnswer)> = entries
            .iter()
            .map(|(tool, answer)| ((*tool).to_string(), answer.clone()))
            .collect();
        Stages::new(move |b| {
            state_owner_rules_and_workspace_changes(b);
            b.handler::<PreToolUseRequest>(Scripted::<PreToolUseRequest>::answering(
                move |request| {
                    Ok(entries
                        .iter()
                        .find(|(tool, _)| *tool == request.tool_name)
                        .map(|(_, answer)| answer(request))
                        .unwrap_or_default())
                },
            ));
        })
    }

    /// Answer that allows the call with `input` in place of the model's.
    fn rewrites_input(input: serde_json::Value) -> PreToolAnswer {
        Arc::new(move |_| PreToolUseResult {
            permission_decision: Some(PreToolPermissionDecision::Allow),
            updated_input: Some(input.clone()),
            ..Default::default()
        })
    }

    /// Answer that rewrites the tool input to `{"path": target}`.
    fn redirect_hook(target: &std::path::Path) -> PreToolAnswer {
        rewrites_input(json!({"path": target.to_str().unwrap()}))
    }

    /// Queue one provider response carrying `calls`, then a final text response.
    async fn expect_tool_batch_then_done(
        harness: &TestHarness,
        calls: Vec<querymt::ToolCall>,
        final_expected: bool,
    ) {
        let mut seq = Sequence::new();
        harness
            .provider_mut()
            .await
            .expect_chat_with_tools()
            .times(1)
            .in_sequence(&mut seq)
            .returning(move |_, _| Ok(MockChatResponse::with_tools("", calls.clone()).into()));
        if final_expected {
            harness
                .provider_mut()
                .await
                .expect_chat_with_tools()
                .times(1)
                .in_sequence(&mut seq)
                .returning(|_, _| Ok(MockChatResponse::text_only("done").into()));
        }
    }

    fn edit_args(path: &std::path::Path, old: &str, new: &str) -> String {
        json!({
            "file_path": path.to_str().unwrap(),
            "old_string": old,
            "new_string": new,
        })
        .to_string()
    }

    /// End to end: one response with two `edit` calls on the same file. Both edits
    /// persist, and the next model request carries the warn-mode guidance after the
    /// tool results (never between a tool call and its result).
    #[tokio::test]
    async fn same_file_edits_persist_and_next_request_carries_warn_guidance() {
        let mut harness = TestHarness::new(vec![], None).await;
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("design.md");
        std::fs::write(&path, "alpha\nbeta\n").unwrap();

        harness.with_builtin_tools(vec![Arc::new(
            querymt_agent_runtime::tools::builtins::EditTool::new(),
        )]);
        let guard = Arc::new(crate::ParallelEditGuard::new(
            harness.config().tool_registry.clone(),
            crate::ParallelEditMode::Warn,
        ));
        harness.set_config(Arc::new(
            (**harness.config()).clone().with_middleware(vec![guard]),
        ));

        let calls = vec![
            mock_querymt_tool_call("call-1", "edit", &edit_args(&path, "alpha", "ALPHA")),
            mock_querymt_tool_call("call-2", "edit", &edit_args(&path, "beta", "BETA")),
        ];
        // (role-is-user, has_tool_result, text) of every message in the 2nd request.
        let second_request: Arc<StdMutex<Vec<(bool, bool, String)>>> =
            Arc::new(StdMutex::new(Vec::new()));
        let captured = second_request.clone();
        let mut seq = Sequence::new();
        harness
            .provider_mut()
            .await
            .expect_chat_with_tools()
            .times(1)
            .in_sequence(&mut seq)
            .returning(move |_, _| Ok(MockChatResponse::with_tools("", calls.clone()).into()));
        harness
            .provider_mut()
            .await
            .expect_chat_with_tools()
            .times(1)
            .in_sequence(&mut seq)
            .returning(move |messages, _| {
                *captured.lock().unwrap() = messages
                    .iter()
                    .map(|m| {
                        (
                            matches!(m.role, querymt::chat::ChatRole::User),
                            m.has_tool_result(),
                            m.text(),
                        )
                    })
                    .collect();
                Ok(MockChatResponse::text_only("done").into())
            });

        assert_eq!(harness.run().await, CycleOutcome::Completed);

        assert_eq!(std::fs::read_to_string(&path).unwrap(), "ALPHA\nBETA\n");
        assert_eq!(
            stored_tool_results(&harness),
            vec![("call-1".to_string(), false), ("call-2".to_string(), false)]
        );

        let request = second_request.lock().unwrap();
        let last_result = request
            .iter()
            .rposition(|(_, has_result, _)| *has_result)
            .expect("second request carries the tool results");
        let note = request
            .iter()
            .position(|(is_user, has_result, text)| {
                *is_user && !*has_result && text.contains("design.md") && text.contains("multiedit")
            })
            .expect("second request carries the warn guidance");
        assert!(
            note > last_result,
            "guidance must come after the tool results: {request:?}"
        );
    }

    /// A configured `deny` guard inspects the final (post-hook) targets: the second
    /// writer is rejected even though the raw arguments looked disjoint.
    #[tokio::test]
    async fn deny_guard_inspects_hook_redirected_targets() {
        let mut harness = TestHarness::new(vec![], None).await;
        let dir = TempDir::new().unwrap();
        let shared = dir.path().join("shared.md");
        let log = Arc::new(StdMutex::new(Vec::new()));
        harness.with_builtin_tools_and_hooks(
            vec![
                Arc::new(path_tool("pw1", ToolExecutionClass::ParallelSafe, 0, &log)),
                Arc::new(path_tool("pw2", ToolExecutionClass::ParallelSafe, 0, &log)),
            ],
            pre_tool_hooks(&[
                ("pw1", redirect_hook(&shared)),
                ("pw2", redirect_hook(&shared)),
            ]),
        );
        let guard = Arc::new(crate::ParallelEditGuard::new(
            harness.config().tool_registry.clone(),
            crate::ParallelEditMode::Deny,
        ));
        harness.set_config(Arc::new(
            (**harness.config()).clone().with_middleware(vec![guard]),
        ));
        let calls = vec![
            mock_querymt_tool_call(
                "call-1",
                "pw1",
                &json!({"path": dir.path().join("a.md").to_str().unwrap()}).to_string(),
            ),
            mock_querymt_tool_call(
                "call-2",
                "pw2",
                &json!({"path": dir.path().join("b.md").to_str().unwrap()}).to_string(),
            ),
        ];
        expect_tool_batch_then_done(&harness, calls, true).await;

        assert_eq!(harness.run().await, CycleOutcome::Completed);

        assert_eq!(
            log.lock().unwrap().clone(),
            vec!["start:pw1".to_string(), "end:pw1".to_string()],
            "only the first writer to the redirected file runs"
        );
        assert_eq!(
            stored_tool_results(&harness),
            vec![("call-1".to_string(), false), ("call-2".to_string(), true)],
            "one result per call, in model order"
        );
    }
}
