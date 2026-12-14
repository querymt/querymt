//! The output-limit recovery through the loop's transitions (moved with
//! `OutputLimitRecoveryMiddleware` from the kernel's `agent/execution/transitions.rs`
//! `genai_trace_tests`, task 8.8; names and assertions are unchanged). The tests drive
//! the kernel through the gated fixture module `output_limit_fixtures_tests`. `request`,
//! `write_file_tool`, `profile_with` and `flushed_call` are copies of the kernel test
//! helpers of the same names, which stay there for other kernel tests.

mod tests {
    use std::sync::Arc;

    use querymt::ToolCall;
    use querymt::chat::{ChatMessage, FinishReason, StreamChunk};
    use querymt_agent_core::events::StopType;
    use querymt_agent_runtime::agent::agent_config::KernelContext;
    use querymt_agent_runtime::agent::core::McpToolState;
    use querymt_agent_runtime::agent::execution::output_limit_fixtures_tests::{
        TimedChunks, after_llm, before_llm_call, call_llm, set_model_profile,
        store_pending_notices, timed_fixture,
    };
    use querymt_agent_runtime::agent::execution::turn::{Turn, TurnEnv};
    use querymt_agent_runtime::agent::execution::{Stage, Step};
    use querymt_agent_runtime::middleware::{PreparedModelRequest, Stop};

    fn request() -> Box<PreparedModelRequest> {
        Box::new(PreparedModelRequest {
            messages: vec![ChatMessage::user().text("SECRET_PROMPT").build()].into(),
            tools: Arc::from([]),
            offered_tools: Arc::from([]),
            estimated_tokens: 1,
            options: Default::default(),
        })
    }

    fn flushed_call(index: usize, id: &str, arguments: &str, invalid: bool) -> StreamChunk {
        let mut extensions = querymt::chat::Extensions::new();
        if invalid {
            extensions.insert(
                querymt::chat::INVALID_INPUT_EXTENSION.to_string(),
                serde_json::Value::Bool(true),
            );
        }
        StreamChunk::ToolUseComplete {
            index,
            tool_call: ToolCall {
                id: id.into(),
                call_type: "function".into(),
                function: querymt::FunctionCall {
                    name: "write_file".into(),
                    arguments: arguments.into(),
                },
            },
            extensions,
        }
    }

    fn write_file_tool() -> querymt::chat::Tool {
        serde_json::from_value(serde_json::json!({
            "type": "function",
            "function": {"name": "write_file", "description": "", "parameters": {"type": "object"}}
        }))
        .unwrap()
    }

    /// A model profile for a streaming provider honouring `support`.
    fn profile_with(
        support: querymt::chat::GenerationOptionSupport,
        caps: Option<querymt_agent_services::model_heuristics::OutputCaps>,
    ) -> Arc<querymt_agent_runtime::middleware::ModelProfile> {
        Arc::new(querymt_agent_runtime::middleware::ModelProfile {
            caps,
            capabilities: querymt::chat::ChatCapabilities::NONE
                .with_streaming(true)
                .with_options(support),
            ..Default::default()
        })
    }

    fn text_reply(text: &str, finish_reason: FinishReason) -> TimedChunks {
        Ok(vec![
            (0, Ok(StreamChunk::Text(text.into()))),
            (0, Ok(StreamChunk::Done { finish_reason })),
        ])
    }

    #[tokio::test]
    async fn escalated_request_uses_the_ceiling_and_history_keeps_only_the_second_reply() {
        use querymt_agent_runtime::test_utils::HookRig;
        use querymt_agent_runtime::test_utils::hook_rig::in_run;

        let (fixture, factory) = timed_fixture(
            true,
            vec![
                text_reply("first, cut off", FinishReason::Length),
                text_reply("second, complete", FinishReason::Stop),
            ],
            "openai",
            None,
        )
        .await;
        factory.set_support(querymt::chat::GenerationOptionSupport::ALL);
        let (mut exec, mut turn) = fixture.turn_with_mcp(McpToolState::empty()).await;
        let mut stack = HookRig::stack_of(crate::OutputLimitRecoveryMiddleware::default());
        let mut prepared = (*request()).clone();
        prepared.tools = vec![write_file_tool()].into();
        set_model_profile(
            &mut exec,
            profile_with(
                querymt::chat::GenerationOptionSupport::ALL,
                Some(querymt_agent_services::model_heuristics::OutputCaps {
                    initial: 32_000,
                    ceiling: 128_000,
                }),
            ),
        );

        // First request: cut off at the initial cap.
        let state = call_llm(
            &fixture.config,
            &Arc::new(prepared.clone()),
            &exec,
            &mut turn,
        )
        .await
        .expect("first request");
        assert!(
            matches!(state, Step::Continue(Stage::AfterReply(_))),
            "{state:?}"
        );
        let state = in_run::after_llm(&mut stack, &exec, &mut turn, state)
            .await
            .expect("middleware");
        assert!(
            matches!(state, Step::Continue(Stage::BeforeRequest)),
            "expected escalation to BeforeLlmCall, got {state:?}"
        );
        assert_eq!(turn.request_overrides.max_tokens, Some(128_000));

        // Retry: same request at the ceiling.
        let state = before_llm_call(&fixture.config, &exec, &mut turn)
            .await
            .expect("before llm call");
        let Step::Continue(Stage::CallModel(request)) = state else {
            panic!("expected CallLlm, got {state:?}");
        };
        // The fixture config has no tools; restore the first request's so the
        // retry takes the same streaming path.
        let mut retry = (*request).clone();
        retry.tools = prepared.tools.clone();
        let state = call_llm(&fixture.config, &Arc::new(retry), &exec, &mut turn)
            .await
            .expect("second request");
        let state = in_run::after_llm(&mut stack, &exec, &mut turn, state)
            .await
            .expect("middleware");
        let Step::Continue(Stage::AfterReply(response)) = state else {
            panic!("expected AfterLlm, got {state:?}");
        };
        let state = after_llm(&fixture.config, &response, &exec, &mut turn)
            .await
            .expect("after llm");

        assert_eq!(
            factory.options_seen(),
            vec![
                querymt::chat::GenerationOptions::NONE,
                querymt::chat::GenerationOptions::NONE.with_max_tokens(128_000),
            ]
        );
        assert!(matches!(state, Step::Continue(Stage::Ending)));
        let history = turn
            .history
            .as_slice()
            .iter()
            .map(|message| format!("{message:?}"))
            .collect::<String>();
        assert!(history.contains("second, complete"), "{history}");
        assert!(
            !history.contains("first, cut off"),
            "the discarded reply must not reach history: {history}"
        );
    }

    fn thinking_reply(finish_reason: FinishReason) -> TimedChunks {
        Ok(vec![
            (0, Ok(StreamChunk::Thinking("pondering the file".into()))),
            (0, Ok(StreamChunk::Done { finish_reason })),
        ])
    }

    /// Replays the sequence that motivated output-limit recovery: a
    /// thinking-only cut-off, an escalation, another cut-off at the
    /// ceiling, a continuation, and finally a normal reply.
    #[tokio::test]
    async fn thinking_only_cutoff_escalates_then_continues_then_succeeds() {
        use querymt::chat::{GenerationOptions, ReasoningEffort};
        use querymt_agent_runtime::test_utils::HookRig;
        use querymt_agent_runtime::test_utils::hook_rig::in_run;

        let (fixture, factory) = timed_fixture(
            true,
            vec![
                thinking_reply(FinishReason::Length),
                thinking_reply(FinishReason::Length),
                text_reply("done", FinishReason::Stop),
            ],
            "openai",
            None,
        )
        .await;
        factory.set_support(querymt::chat::GenerationOptionSupport::ALL);
        let (mut exec, mut turn) = fixture.turn_with_mcp(McpToolState::empty()).await;
        let mut middleware = HookRig::stack_of(crate::OutputLimitRecoveryMiddleware::default());
        let tools: Arc<[querymt::chat::Tool]> = vec![write_file_tool()].into();
        let instruction_marker = "cut off by the output-token limit";

        // Request 1: initial cap, thinking only, cut off -> escalate.
        set_model_profile(
            &mut exec,
            profile_with(
                querymt::chat::GenerationOptionSupport::ALL,
                Some(querymt_agent_services::model_heuristics::OutputCaps {
                    initial: 32_000,
                    ceiling: 128_000,
                }),
            ),
        );
        let mut prepared = (*request()).clone();
        prepared.tools = tools.clone();
        let state = call_llm(&fixture.config, &Arc::new(prepared), &exec, &mut turn)
            .await
            .expect("request 1");
        let state = in_run::after_llm(&mut middleware, &exec, &mut turn, state)
            .await
            .expect("middleware 1");
        assert!(
            matches!(state, Step::Continue(Stage::BeforeRequest)),
            "expected escalation, got {state:?}"
        );
        assert_eq!(turn.request_overrides.max_tokens, Some(128_000));

        // Request 2: ceiling, thinking only again -> not escalated twice, stops.
        let state = before_llm_call(&fixture.config, &exec, &mut turn)
            .await
            .expect("before 2");
        let Step::Continue(Stage::CallModel(request)) = state else {
            panic!("expected CallLlm, got {state:?}");
        };
        let mut retry = (*request).clone();
        retry.tools = tools.clone();
        let state = call_llm(&fixture.config, &Arc::new(retry), &exec, &mut turn)
            .await
            .expect("request 2");
        let state = in_run::after_llm(&mut middleware, &exec, &mut turn, state)
            .await
            .expect("middleware 2");
        let Step::Continue(Stage::AfterReply(response)) = state else {
            panic!("expected AfterLlm, got {state:?}");
        };
        let state = after_llm(&fixture.config, &response, &exec, &mut turn)
            .await
            .expect("after 2");
        assert!(
            matches!(
                state,
                Step::Continue(Stage::Stopping(Stop {
                    stop_type: StopType::ModelTokenLimit,
                    ..
                }))
            ),
            "got {state:?}"
        );

        // Stop -> continuation with instruction, ceiling and lowered effort.
        let state = in_run::stopped(&mut middleware, &exec, &mut turn, state)
            .await
            .expect("on_stopped");
        assert!(
            matches!(state, Step::Continue(Stage::BeforeRequest)),
            "expected continuation, got {state:?}"
        );
        assert_eq!(
            turn.request_overrides,
            GenerationOptions::NONE
                .with_max_tokens(128_000)
                .with_reasoning_effort(ReasoningEffort::Medium)
        );

        // Request 3: carries the stored instruction and succeeds. The loop
        // stores queued notices right before the request.
        store_pending_notices(&exec, &mut turn)
            .await
            .expect("store notice");
        let state = before_llm_call(&fixture.config, &exec, &mut turn)
            .await
            .expect("before 3");
        let Step::Continue(Stage::CallModel(request)) = state else {
            panic!("expected CallLlm, got {state:?}");
        };
        assert!(
            request
                .messages
                .iter()
                .any(|message| format!("{message:?}").contains(instruction_marker)),
            "continuation request must include the instruction"
        );
        let mut last = (*request).clone();
        last.tools = tools;
        let state = call_llm(&fixture.config, &Arc::new(last), &exec, &mut turn)
            .await
            .expect("request 3");
        let state = in_run::after_llm(&mut middleware, &exec, &mut turn, state)
            .await
            .expect("middleware 3");
        let Step::Continue(Stage::AfterReply(response)) = state else {
            panic!("expected AfterLlm, got {state:?}");
        };
        assert_eq!(
            turn.history
                .as_slice()
                .iter()
                .filter(|message| format!("{message:?}").contains(instruction_marker))
                .count(),
            1,
            "instruction stays in history after the normal reply, once"
        );
        let state = after_llm(&fixture.config, &response, &exec, &mut turn)
            .await
            .expect("after 3");

        assert!(matches!(state, Step::Continue(Stage::Ending)), "{state:?}");
        assert_eq!(
            factory.options_seen(),
            vec![
                GenerationOptions::NONE,
                GenerationOptions::NONE.with_max_tokens(128_000),
                GenerationOptions::NONE
                    .with_max_tokens(128_000)
                    .with_reasoning_effort(ReasoningEffort::Medium),
            ]
        );
        let history = turn
            .history
            .as_slice()
            .iter()
            .map(|message| format!("{message:?}"))
            .collect::<String>();
        assert!(history.contains("done"), "{history}");
        assert!(
            !history.contains("pondering the file"),
            "thinking-only replies must not be stored: {history}"
        );
    }

    /// One model step as the execution loop runs it: step-start middleware,
    /// request preparation, the call, and after-llm middleware. Asserts the
    /// prepared request answers every tool call.
    async fn model_step(
        config: &Arc<KernelContext>,
        exec: &TurnEnv,
        turn: &mut Turn,
        middleware: &mut querymt_agent_runtime::middleware::TurnStack,
        tools: &Arc<[querymt::chat::Tool]>,
    ) -> Step {
        let state =
            querymt_agent_runtime::test_utils::hook_rig::in_run::step_start(middleware, exec, turn)
                .await
                .unwrap();
        assert!(matches!(state, Step::Continue(Stage::BeforeRequest)));
        let state = before_llm_call(config, exec, turn)
            .await
            .expect("before llm call");
        let Step::Continue(Stage::CallModel(request)) = state else {
            panic!("expected CallLlm, got {state:?}");
        };
        let mut probe = request.messages.to_vec();
        assert!(
            querymt_agent_core::model::answer_unanswered_tool_calls(&mut probe).is_empty(),
            "request must answer every call"
        );
        let mut request = (*request).clone();
        request.tools = tools.clone();
        request.offered_tools = tools.clone();
        let state = call_llm(config, &Arc::new(request), exec, turn)
            .await
            .expect("call llm");
        querymt_agent_runtime::test_utils::hook_rig::in_run::after_llm(
            middleware, exec, turn, state,
        )
        .await
        .unwrap()
    }

    /// Replays session 01a16d18: escalation succeeds, a later step of the
    /// same turn is cut off inside a flushed (invalid) `write_file`, and
    /// the continuation must keep the escalated cap and answer the call.
    #[tokio::test]
    async fn later_cutoff_in_an_escalated_turn_keeps_the_cap_and_answers_the_call() {
        use querymt::chat::GenerationOptions;
        use querymt_agent_runtime::test_utils::HookRig;
        use querymt_agent_runtime::test_utils::hook_rig::in_run;

        let (fixture, factory) = timed_fixture(
            true,
            vec![
                text_reply("first, cut off", FinishReason::Length),
                text_reply("researching", FinishReason::Stop),
                Ok(vec![
                    (0, Ok(StreamChunk::Text("Writing reconcile.rs now.".into()))),
                    (
                        0,
                        Ok(StreamChunk::ToolUseStart {
                            index: 1,
                            id: "toolu_cut".into(),
                            name: "write_file".into(),
                        }),
                    ),
                    (
                        0,
                        Ok(flushed_call(
                            1,
                            "toolu_cut",
                            r#"{"path": "reconcile.rs""#,
                            true,
                        )),
                    ),
                    (
                        0,
                        Ok(StreamChunk::Done {
                            finish_reason: FinishReason::Length,
                        }),
                    ),
                ]),
                text_reply("continued", FinishReason::Stop),
            ],
            "openai",
            None,
        )
        .await;
        factory.set_support(querymt::chat::GenerationOptionSupport::ALL);
        let (mut exec, mut turn) = fixture.turn_with_mcp(McpToolState::empty()).await;
        let mut middleware = HookRig::stack_of(crate::OutputLimitRecoveryMiddleware::default());
        let tools: Arc<[querymt::chat::Tool]> = vec![write_file_tool()].into();
        set_model_profile(
            &mut exec,
            profile_with(
                querymt::chat::GenerationOptionSupport::ALL,
                Some(querymt_agent_services::model_heuristics::OutputCaps {
                    initial: 32_000,
                    ceiling: 128_000,
                }),
            ),
        );

        let config = fixture.config.clone();
        let mw = &mut middleware;

        // 1: cut off at 32k -> escalate.
        let state = model_step(&config, &exec, &mut turn, mw, &tools).await;
        assert!(
            matches!(state, Step::Continue(Stage::BeforeRequest)),
            "expected escalation"
        );
        // 2: escalated retry succeeds.
        let Step::Continue(Stage::AfterReply(response)) =
            model_step(&config, &exec, &mut turn, mw, &tools).await
        else {
            panic!("expected AfterLlm");
        };
        let state = after_llm(&fixture.config, &response, &exec, &mut turn)
            .await
            .unwrap();
        assert!(matches!(state, Step::Continue(Stage::Ending)));
        // 3: a later step of the same turn starts without overrides, is sent at
        // 128k, and is cut off inside a flushed invalid call.
        assert!(turn.request_overrides.is_empty());
        let Step::Continue(Stage::AfterReply(response)) =
            model_step(&config, &exec, &mut turn, mw, &tools).await
        else {
            panic!("a second cut-off must not escalate again");
        };
        let state = after_llm(&fixture.config, &response, &exec, &mut turn)
            .await
            .unwrap();
        assert!(matches!(
            state,
            Step::Continue(Stage::Stopping(Stop {
                stop_type: StopType::ModelTokenLimit,
                ..
            }))
        ));
        // 4: continuation at the escalated cap, with the call answered.
        let state = in_run::stopped(mw, &exec, &mut turn, state).await.unwrap();
        assert!(
            matches!(state, Step::Continue(Stage::BeforeRequest)),
            "expected continuation"
        );
        let Step::Continue(Stage::AfterReply(_)) =
            model_step(&config, &exec, &mut turn, mw, &tools).await
        else {
            panic!("expected AfterLlm");
        };

        let max_tokens: Vec<_> = factory
            .options_seen()
            .iter()
            .map(|options: &GenerationOptions| options.max_tokens)
            .collect();
        assert_eq!(
            max_tokens,
            vec![None, Some(128_000), Some(128_000), Some(128_000)]
        );
    }
}
