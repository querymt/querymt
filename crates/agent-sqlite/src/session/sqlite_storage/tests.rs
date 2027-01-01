use std::collections::HashMap;

use querymt::LLMParams;
use querymt::chat::ChatRole;
use rusqlite::Connection;

use querymt_agent_core::agent_mode::AgentMode;
use querymt_agent_core::events::{AgentEventKind, DurableEvent, EventOrigin};
use querymt_agent_core::model::{AgentMessage, MessagePart};
use querymt_agent_core::protocol::{ContentBlock, ImageContent, TextContent};
use querymt_agent_core::session::domain::ForkOrigin;
use querymt_agent_core::session::error::SessionResult;
use querymt_agent_core::session::lifecycle::{
    ArchiveFilter, ResolutionFilter, SessionLifecycleFilter, SessionLifecyclePatch,
};
use querymt_agent_core::session::projection::{
    EventJournal, HistoryPageDirection, NewDurableEvent, RecentModelEntry, SessionScope, ViewStore,
};
use querymt_agent_core::session::store::{RemoteSessionBookmark, SessionStore};
use querymt_agent_core::session_control::{SessionControlState, SessionModelBinding};

use super::SqliteStorage;
use super::event_journal::LAST_UNFINISHED_RUN_SQL;
use super::migrations::{MIGRATIONS, apply_migrations};
use querymt_agent_core::session::domain::{Delegation, DelegationStatus};

#[tokio::test]
async fn workspace_less_peer_create_and_fork_keep_their_origins_after_reopen() {
    use querymt_agent_core::session::domain_schedule::ScheduleOrigin;

    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("sessions.db");
    let storage = SqliteStorage::connect(db.clone()).await.unwrap();
    let origin = ScheduleOrigin::Peer {
        host: "owner".into(),
        peer: "creator".into(),
    };
    let created = storage.create_peer_session(origin.clone()).await.unwrap();
    let source = storage
        .create_session(None, Some(dir.path().to_owned()), None, None)
        .await
        .unwrap();
    let point = "saved-message";
    storage
        .add_message(
            &source.public_id,
            AgentMessage {
                id: point.into(),
                session_id: source.public_id.clone(),
                role: ChatRole::User,
                parts: vec![MessagePart::Text {
                    content: "saved history".into(),
                }],
                created_at: 1,
                parent_message_id: None,
                source_provider: None,
                source_model: None,
            },
        )
        .await
        .unwrap();
    let forked = storage
        .fork_peer_session(&source.public_id, point, origin.clone())
        .await
        .unwrap();
    drop(storage);

    let storage = SqliteStorage::connect(db).await.unwrap();
    for id in [&created.public_id, &forked] {
        assert_eq!(
            storage.peer_session_origin(id).await.unwrap(),
            Some(origin.clone())
        );
        assert!(
            storage
                .get_session(id)
                .await
                .unwrap()
                .unwrap()
                .cwd
                .is_none()
        );
    }
    assert_eq!(storage.get_history(&forked).await.unwrap().len(), 1);
    assert_eq!(
        storage
            .peer_session_origin(&source.public_id)
            .await
            .unwrap(),
        None
    );
}

#[tokio::test]
async fn fork_isolation_intent_is_atomic_and_survives_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("sessions.db");
    let storage = SqliteStorage::connect(db.clone()).await.unwrap();
    let source = storage
        .create_session(None, None, None, None)
        .await
        .unwrap();
    let message = AgentMessage {
        id: "fork-intent-message".into(),
        session_id: source.public_id.clone(),
        role: ChatRole::User,
        parts: vec![],
        created_at: 1,
        parent_message_id: None,
        source_provider: None,
        source_model: None,
    };
    storage
        .add_message(&source.public_id, message)
        .await
        .unwrap();
    let intent = querymt_agent_core::session::store::PendingForkIsolation {
        source_session_id: source.public_id.clone(),
        source_cwd: dir.path().to_path_buf(),
        options: querymt_agent_core::worktree::domain::WorkspaceCreationOptions {
            execution: querymt_agent_core::worktree::domain::ExecutionMode::Worktree,
            baseline: querymt_agent_core::worktree::domain::BaselineMode::CurrentWorkingTree,
            base_ref: None,
        },
        handoff_workspace_id: None,
    };
    storage
        .run_blocking(|conn| {
            conn.execute_batch(
                "CREATE TRIGGER reject_fork_intent BEFORE INSERT ON session_fork_isolation_intents
             BEGIN SELECT RAISE(ABORT, 'injected intent failure'); END;",
            )?;
            Ok(())
        })
        .await
        .unwrap();
    assert!(
        storage
            .fork_session_with_isolation_intent(
                &source.public_id,
                "fork-intent-message",
                ForkOrigin::User,
                Some(intent.clone()),
            )
            .await
            .is_err()
    );
    assert_eq!(storage.list_sessions().await.unwrap().len(), 1);
    assert_eq!(
        storage.get_history(&source.public_id).await.unwrap().len(),
        1
    );
    storage
        .run_blocking(|conn| {
            conn.execute_batch("DROP TRIGGER reject_fork_intent;")?;
            Ok(())
        })
        .await
        .unwrap();
    let fork_id = storage
        .fork_session_with_isolation_intent(
            &source.public_id,
            "fork-intent-message",
            ForkOrigin::User,
            Some(intent.clone()),
        )
        .await
        .unwrap();
    drop(storage);
    let reopened = SqliteStorage::connect(db).await.unwrap();
    assert_eq!(
        reopened.get_pending_fork_isolation(&fork_id).await.unwrap(),
        Some(intent)
    );
    assert_eq!(reopened.get_history(&fork_id).await.unwrap().len(), 1);
    assert!(
        reopened
            .get_pending_fork_isolation(&source.public_id)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn prompt_blocks_round_trip_through_persistence_and_fork() {
    let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
    let session = storage
        .create_session(Some("source".to_string()), None, None, None)
        .await
        .unwrap();
    let message = AgentMessage {
        id: "message-1".to_string(),
        session_id: session.public_id.clone(),
        role: ChatRole::User,
        parts: vec![MessagePart::Prompt {
            blocks: vec![
                ContentBlock::Text(TextContent::new("before")),
                ContentBlock::Image(ImageContent::new("AQID", "image/png")),
                ContentBlock::Text(TextContent::new("after")),
            ],
        }],
        created_at: 1,
        parent_message_id: None,
        source_provider: None,
        source_model: None,
    };
    storage
        .add_message(&session.public_id, message.clone())
        .await
        .unwrap();

    let history = storage.get_history(&session.public_id).await.unwrap();
    assert_eq!(history[0].parts, message.parts);

    let fork_id = storage
        .fork_session(&session.public_id, "message-1", ForkOrigin::User)
        .await
        .unwrap();
    let fork_history = storage.get_history(&fork_id).await.unwrap();
    assert_eq!(fork_history.len(), 1);
    assert_eq!(fork_history[0].parts, message.parts);
}

#[tokio::test]
async fn legacy_reasoning_row_resaves_as_canonical_persistence() {
    let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
    let source = storage
        .create_session(Some("legacy-source".to_string()), None, None, None)
        .await
        .unwrap();
    let message = AgentMessage {
        id: "legacy-reasoning".to_string(),
        session_id: source.public_id.clone(),
        role: ChatRole::Assistant,
        parts: vec![MessagePart::Reasoning {
            item: querymt::chat::ChatReasoningItem {
                id: None,
                summary: Vec::new(),
                content: vec![querymt::chat::ChatReasoningPart::text("old thought")],
                encrypted_content: None,
                signature: Some("legacy-signature".into()),
                status: None,
                extensions: Default::default(),
            },
            time_ms: Some(7),
        }],
        created_at: 1,
        parent_message_id: None,
        source_provider: None,
        source_model: None,
    };
    storage
        .add_message(&source.public_id, message)
        .await
        .unwrap();

    let legacy_json = serde_json::json!({
        "type": "Reasoning",
        "data": {
            "content": "old thought",
            "signature": "legacy-signature",
            "time_ms": 7
        }
    })
    .to_string();
    storage
        .conn_for_test()
        .lock()
        .execute(
            "UPDATE message_parts SET content_json = ? WHERE message_id = (SELECT id FROM messages WHERE public_id = ?)",
            rusqlite::params![legacy_json, "legacy-reasoning"],
        )
        .unwrap();

    let mut reloaded = storage
        .get_history(&source.public_id)
        .await
        .unwrap()
        .remove(0);
    let MessagePart::Reasoning { item, .. } = &reloaded.parts[0] else {
        panic!("expected normalized reasoning part");
    };
    assert_eq!(item.visible_text(), "old thought");
    assert_eq!(item.signature.as_deref(), Some("legacy-signature"));

    let destination = storage
        .create_session(Some("canonical-destination".to_string()), None, None, None)
        .await
        .unwrap();
    reloaded.id = "canonical-reasoning".to_string();
    reloaded.session_id = destination.public_id.clone();
    storage
        .add_message(&destination.public_id, reloaded)
        .await
        .unwrap();

    let saved: String = storage
        .conn_for_test()
        .lock()
        .query_row(
            "SELECT content_json FROM message_parts WHERE message_id = (SELECT id FROM messages WHERE public_id = ?)",
            ["canonical-reasoning"],
            |row| row.get(0),
        )
        .unwrap();
    let saved: serde_json::Value = serde_json::from_str(&saved).unwrap();
    assert_eq!(saved["type"], "Reasoning");
    assert!(saved["data"]["content"].is_array());
    assert_eq!(saved["data"]["content"][0]["text"], "old thought");
    assert_eq!(saved["data"]["signature"], "legacy-signature");
}

#[tokio::test]
async fn canonical_output_part_round_trips_through_sqlite_reload() {
    use querymt::chat::{
        ChatFunctionCallItem, ChatMessageItem, ChatMessagePart, ChatOpaqueItem, ChatOutput,
        ChatOutputItem, ChatOutputProvenance, ChatOutputStatus, ChatReasoningItem,
    };

    let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
    let session = storage
        .create_session(Some("source".to_string()), None, None, None)
        .await
        .unwrap();

    let output = ChatOutput {
        response_id: Some("resp_1".into()),
        status: Some(ChatOutputStatus::Completed),
        provenance: Some(ChatOutputProvenance {
            provider: "openai".into(),
            protocol: "responses".into(),
            model: "gpt-5".into(),
            endpoint: "https://api.openai.com/v1/responses".into(),
        }),
        items: vec![
            // Encrypted-only reasoning: no visible summary, opaque continuation.
            ChatOutputItem::Reasoning(ChatReasoningItem {
                id: Some("reasoning_1".into()),
                summary: Vec::new(),
                content: Vec::new(),
                encrypted_content: Some("encrypted-continuation".into()),
                signature: Some("sig-1".into()),
                status: None,
                extensions: Default::default(),
            }),
            ChatOutputItem::Message(ChatMessageItem {
                id: Some("message_1".into()),
                role: ChatRole::Assistant,
                phase: None,
                status: None,
                parts: vec![ChatMessagePart::Text {
                    text: "answer".into(),
                    annotations: Vec::new(),
                    extensions: Default::default(),
                }],
                extensions: Default::default(),
            }),
            ChatOutputItem::FunctionCall(ChatFunctionCallItem {
                item_id: Some("item_1".into()),
                call_id: "call_1".into(),
                name: "lookup".into(),
                arguments: "{\"query\":\"rust\",\"raw\": 1 }".into(),
                status: None,
                extensions: Default::default(),
            }),
            ChatOutputItem::Opaque(ChatOpaqueItem {
                original_type: "future_action".into(),
                payload: serde_json::json!({"vendor": true}),
            }),
        ],
        ..ChatOutput::default()
    };
    let message = AgentMessage {
        id: "assistant-1".to_string(),
        session_id: session.public_id.clone(),
        role: ChatRole::Assistant,
        parts: vec![MessagePart::Output { output }],
        created_at: 1,
        parent_message_id: None,
        source_provider: Some("openai".to_string()),
        source_model: Some("gpt-5".to_string()),
    };
    storage
        .add_message(&session.public_id, message)
        .await
        .unwrap();

    let history = storage.get_history(&session.public_id).await.unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(
        history[0].parts.len(),
        1,
        "one canonical part, no duplicates"
    );

    let MessagePart::Output { output: reloaded } = &history[0].parts[0] else {
        panic!("expected canonical Output part after reload");
    };
    assert_eq!(reloaded.items.len(), 4);

    let ChatOutputItem::Reasoning(reasoning) = &reloaded.items[0] else {
        panic!("expected reasoning item");
    };
    assert!(reasoning.summary.is_empty());
    assert_eq!(
        reasoning.encrypted_content.as_deref(),
        Some("encrypted-continuation"),
        "encrypted-only reasoning survives reload"
    );
    assert_eq!(reasoning.signature.as_deref(), Some("sig-1"));

    let ChatOutputItem::FunctionCall(call) = &reloaded.items[2] else {
        panic!("expected function call item");
    };
    assert_eq!(call.call_id, "call_1");
    assert_eq!(call.item_id.as_deref(), Some("item_1"));
    assert_eq!(
        call.arguments, "{\"query\":\"rust\",\"raw\": 1 }",
        "raw arguments reload byte-exact"
    );

    assert!(matches!(reloaded.items[3], ChatOutputItem::Opaque(_)));

    // Reloaded history projects once into provider request content without
    // duplicated parts. Without a native target the turn becomes the canonical
    // portable output: message text and call arguments, each exactly once, with
    // the call ID retained for correlation and native/opaque state removed.
    let chat = history[0].to_chat_message().unwrap();
    let portable = chat
        .output()
        .expect("portable projection retains canonical call correlation");
    assert!(
        !portable.requires_item_aware_fidelity(),
        "portable projection carries no native structured continuation"
    );
    assert!(
        portable
            .function_calls()
            .any(|call| call.call_id == "call_1"),
        "portable projection retains the call ID for call/result correlation"
    );
    assert_eq!(
        portable.items.len(),
        2,
        "encrypted-only reasoning and opaque items are dropped"
    );
    let call = portable
        .function_calls()
        .next()
        .expect("portable projection keeps the canonical function call");
    assert_eq!(call.call_id, "call_1");
    assert!(
        call.item_id.is_none(),
        "native item identity is stripped from the portable projection"
    );
    assert_eq!(
        call.arguments, "{\"query\":\"rust\",\"raw\": 1 }",
        "call arguments stay byte-exact"
    );
    let projected = chat.portable_input_parts();
    let text_parts = projected
        .iter()
        .filter(|part| part.as_text().is_some())
        .count();
    assert_eq!(
        text_parts, 1,
        "message text projects to input; calls stay canonical"
    );
}

fn structured_tool_exchange(session_id: &str) -> (AgentMessage, AgentMessage, AgentMessage) {
    use querymt::chat::{
        ChatFunctionCallItem, ChatMessageItem, ChatMessagePart, ChatOutput, ChatOutputItem,
    };

    let assistant = AgentMessage {
        id: "assistant-turn".to_string(),
        session_id: session_id.to_string(),
        role: ChatRole::Assistant,
        parts: vec![MessagePart::Output {
            output: ChatOutput {
                items: vec![
                    ChatOutputItem::Message(ChatMessageItem {
                        id: None,
                        role: ChatRole::Assistant,
                        phase: None,
                        status: None,
                        parts: vec![ChatMessagePart::Text {
                            text: "running lookup".into(),
                            annotations: Vec::new(),
                            extensions: Default::default(),
                        }],
                        extensions: Default::default(),
                    }),
                    ChatOutputItem::FunctionCall(ChatFunctionCallItem {
                        item_id: Some("item_1".into()),
                        call_id: "call_1".into(),
                        name: "lookup".into(),
                        arguments: "{\"query\":\"rust\"}".into(),
                        status: None,
                        extensions: Default::default(),
                    }),
                ],
                ..ChatOutput::default()
            },
        }],
        created_at: 1,
        parent_message_id: None,
        source_provider: Some("openai".to_string()),
        source_model: Some("gpt-5".to_string()),
    };
    let result = AgentMessage {
        id: "result-turn".to_string(),
        session_id: session_id.to_string(),
        role: ChatRole::User,
        parts: vec![MessagePart::ToolResult {
            call_id: "call_1".to_string(),
            content: vec![querymt::chat::ToolResultPart::text("result payload")],
            is_error: false,
            tool_name: Some("lookup".to_string()),
            tool_arguments: Some("{\"query\":\"rust\"}".to_string()),
            compacted_at: None,
        }],
        created_at: 2,
        parent_message_id: None,
        source_provider: None,
        source_model: None,
    };
    let follow_up = AgentMessage {
        id: "user-follow-up".to_string(),
        session_id: session_id.to_string(),
        role: ChatRole::User,
        parts: vec![MessagePart::Text {
            content: "and now?".to_string(),
        }],
        created_at: 3,
        parent_message_id: None,
        source_provider: None,
        source_model: None,
    };
    (assistant, result, follow_up)
}

/// History edits delete structured output together with its projections: after
/// an edit frontier, neither the canonical payload nor any projection survives
/// in storage, so nothing stale can be resurrected on reload.
#[tokio::test]
async fn edit_removes_structured_authority_without_resurrection() {
    let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
    let session = storage
        .create_session(Some("source".to_string()), None, None, None)
        .await
        .unwrap();
    let (assistant, result, follow_up) = structured_tool_exchange(&session.public_id);
    for message in [&assistant, &result, &follow_up] {
        storage
            .add_message(&session.public_id, message.clone())
            .await
            .unwrap();
    }

    // Edit frontier at the assistant turn removes the whole dependency group.
    let deleted = storage
        .delete_messages_after(&session.public_id, "assistant-turn")
        .await
        .unwrap();
    assert_eq!(deleted, 3);

    let history = storage.get_history(&session.public_id).await.unwrap();
    assert!(history.is_empty(), "edit frontier drops the exchange");

    // No sidecar: a full storage scan finds no structured residue.
    let conn = storage.conn_for_test();
    let conn = conn.lock();
    let residue: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM message_parts WHERE part_type = 'output'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(residue, 0, "no hidden structured sidecar remains");
}

/// Pruning replaces result content with placeholders but keeps the
/// call/result mapping, so structured replay never dangles.
#[tokio::test]
async fn pruning_keeps_call_result_mapping_for_structured_turns() {
    let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
    let session = storage
        .create_session(Some("source".to_string()), None, None, None)
        .await
        .unwrap();
    let (assistant, result, follow_up) = structured_tool_exchange(&session.public_id);
    for message in [&assistant, &result, &follow_up] {
        storage
            .add_message(&session.public_id, message.clone())
            .await
            .unwrap();
    }

    let updated = storage
        .mark_tool_results_compacted(&session.public_id, &["call_1".to_string()])
        .await
        .unwrap();
    assert_eq!(updated, 1);

    let history = storage.get_history(&session.public_id).await.unwrap();
    assert_eq!(history.len(), 3);

    // The canonical structured output part is untouched by pruning.
    let MessagePart::Output { output } = &history[0].parts[0] else {
        panic!("structured authority must be maintained across pruning");
    };
    assert_eq!(output.items.len(), 2);
    assert_eq!(
        history[0].parts, assistant.parts,
        "canonical output is byte-identical after pruning"
    );

    // The result still references the original call ID with placeholder content.
    let chat = history[1].to_chat_message().unwrap();
    let result = chat
        .portable_input_parts()
        .into_iter()
        .find_map(|part| match part {
            querymt::chat::ChatInputPart::ToolResult(result) => Some(result),
            _ => None,
        })
        .expect("tool result still present");
    assert_eq!(result.call_id, "call_1");
    assert_eq!(
        result.parts[0].as_text(),
        Some("[Old tool result content cleared; retrieve it with session_history call_id=call_1]")
    );
}

/// Rich media in structured output must survive storage reload with MIME
/// parameters, filename/detail, source form, and provider-reference scope
/// intact — and an unresolved reference must not imply renderable bytes.
#[tokio::test]
async fn structured_output_media_round_trips_through_sqlite_reload() {
    use querymt::chat::{
        ChatMessageItem, ChatMessagePart, ChatOutput, ChatOutputItem, ChatOutputProvenance,
        MediaKind, MediaPart, MediaSource,
    };

    let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
    let session = storage
        .create_session(Some("source".to_string()), None, None, None)
        .await
        .unwrap();

    let origin = ChatOutputProvenance {
        provider: "provider-a".into(),
        protocol: "responses".into(),
        model: "model-a".into(),
        endpoint: "https://a.invalid/v1/responses".into(),
    };

    let mut inline = MediaPart::new(
        MediaKind::Document,
        Some("application/pdf; charset=binary".parse().unwrap()),
        MediaSource::Inline {
            data: vec![0x25, 0x50, 0x44, 0x46],
        },
    )
    .unwrap();
    inline.filename = Some("report.pdf".into());
    inline.detail = Some("high".into());

    let mut reference = MediaPart::new(
        MediaKind::Document,
        None,
        MediaSource::ProviderFile {
            file_id: "file_abc".into(),
            origin: origin.clone(),
        },
    )
    .unwrap();
    reference.filename = Some("remote.pdf".into());

    let message = AgentMessage {
        id: "media-turn".to_string(),
        session_id: session.public_id.clone(),
        role: ChatRole::Assistant,
        parts: vec![MessagePart::Output {
            output: ChatOutput {
                provenance: Some(origin.clone()),
                items: vec![ChatOutputItem::Message(ChatMessageItem {
                    id: None,
                    role: ChatRole::Assistant,
                    phase: None,
                    status: None,
                    parts: vec![
                        ChatMessagePart::Media(Box::new(inline.clone())),
                        ChatMessagePart::Media(Box::new(reference.clone())),
                    ],
                    extensions: Default::default(),
                })],
                ..ChatOutput::default()
            },
        }],
        created_at: 1,
        parent_message_id: None,
        source_provider: Some("provider-a".to_string()),
        source_model: Some("model-a".to_string()),
    };
    storage
        .add_message(&session.public_id, message.clone())
        .await
        .unwrap();

    let history = storage.get_history(&session.public_id).await.unwrap();
    assert_eq!(
        history[0].parts, message.parts,
        "media survives reload exactly"
    );

    let MessagePart::Output { output } = &history[0].parts[0] else {
        panic!("expected canonical output part");
    };
    let ChatOutputItem::Message(item) = &output.items[0] else {
        panic!("expected message item");
    };
    let ChatMessagePart::Media(reloaded_inline) = &item.parts[0] else {
        panic!("expected inline media");
    };
    assert_eq!(**reloaded_inline, inline);
    let media_type = reloaded_inline.media_type().unwrap();
    assert_eq!(media_type.type_(), "application");
    assert_eq!(media_type.subtype(), "pdf");
    assert_eq!(media_type.parameter("charset"), Some("binary"));

    let ChatMessagePart::Media(reloaded_reference) = &item.parts[1] else {
        panic!("expected provider reference media");
    };
    assert_eq!(**reloaded_reference, reference);
    assert!(matches!(
        &reloaded_reference.source(),
        MediaSource::ProviderFile { file_id, origin: o } if file_id == "file_abc" && o == &origin
    ));
    assert!(matches!(
        reloaded_reference.source(),
        MediaSource::ProviderFile { .. }
    ));
}

/// End-to-end roundtrip: response -> persist -> reload -> tool result ->
/// second request. The reloaded assistant turn must replay through the provider
/// conversion with exact raw arguments, preserved order, distinct item/call
/// IDs, encrypted reasoning continuation, and no duplicate projected items.
#[tokio::test]
async fn structured_response_persist_reload_then_second_request_round_trips() {
    use querymt::chat::{
        ChatFunctionCallItem, ChatMessageItem, ChatMessagePart, ChatOutput, ChatOutputItem,
        ChatOutputProvenance, ChatOutputStatus, ChatReasoningItem, ChatReasoningPart,
        ToolResultPart,
    };

    let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
    let session = storage
        .create_session(Some("source".to_string()), None, None, None)
        .await
        .unwrap();

    // Raw (non-canonical) argument text must survive byte-exact.
    let raw_arguments = r#"{"query":"rust","limit": 2 }"#;

    let output = ChatOutput {
        response_id: Some("resp_e2e".into()),
        status: Some(ChatOutputStatus::Completed),
        provenance: Some(ChatOutputProvenance {
            provider: "openai".into(),
            protocol: "responses".into(),
            model: "gpt-5".into(),
            endpoint: "https://api.openai.com/v1/responses".into(),
        }),
        items: vec![
            ChatOutputItem::Reasoning(ChatReasoningItem {
                id: Some("reasoning_e2e".into()),
                summary: vec![ChatReasoningPart::text("thinking")],
                content: Vec::new(),
                encrypted_content: Some("encrypted-continuation-e2e".into()),
                signature: Some("sig-e2e".into()),
                status: None,
                extensions: Default::default(),
            }),
            ChatOutputItem::Message(ChatMessageItem {
                id: Some("message_e2e".into()),
                role: ChatRole::Assistant,
                phase: None,
                status: None,
                parts: vec![ChatMessagePart::Text {
                    text: "running lookup".into(),
                    annotations: Vec::new(),
                    extensions: Default::default(),
                }],
                extensions: Default::default(),
            }),
            ChatOutputItem::FunctionCall(ChatFunctionCallItem {
                item_id: Some("fc_item_e2e".into()),
                call_id: "call_e2e".into(),
                name: "lookup".into(),
                arguments: raw_arguments.into(),
                status: None,
                extensions: Default::default(),
            }),
        ],
        ..ChatOutput::default()
    };

    let assistant = AgentMessage {
        id: "assistant-e2e".to_string(),
        session_id: session.public_id.clone(),
        role: ChatRole::Assistant,
        parts: vec![MessagePart::Output { output }],
        created_at: 1,
        parent_message_id: None,
        source_provider: Some("openai".to_string()),
        source_model: Some("gpt-5".to_string()),
    };
    let prompt = AgentMessage {
        id: "user-e2e".to_string(),
        session_id: session.public_id.clone(),
        role: ChatRole::User,
        parts: vec![MessagePart::Text {
            content: "look it up".to_string(),
        }],
        created_at: 0,
        parent_message_id: None,
        source_provider: None,
        source_model: None,
    };
    let result = AgentMessage {
        id: "result-e2e".to_string(),
        session_id: session.public_id.clone(),
        role: ChatRole::User,
        parts: vec![MessagePart::ToolResult {
            call_id: "call_e2e".to_string(),
            content: vec![ToolResultPart::text("result payload")],
            is_error: false,
            tool_name: Some("lookup".to_string()),
            tool_arguments: Some(raw_arguments.to_string()),
            compacted_at: None,
        }],
        created_at: 2,
        parent_message_id: None,
        source_provider: None,
        source_model: None,
    };

    for message in [&prompt, &assistant, &result] {
        storage
            .add_message(&session.public_id, message.clone())
            .await
            .unwrap();
    }

    // Reload from storage and convert to the provider request view.
    let history = storage.get_history(&session.public_id).await.unwrap();
    assert_eq!(history.len(), 3);

    let reloaded_assistant = &history[1];
    let MessagePart::Output { output: reloaded } = &reloaded_assistant.parts[0] else {
        panic!("expected canonical Output part after reload");
    };
    assert_eq!(
        reloaded.items.len(),
        3,
        "no duplicate projected items after reload"
    );

    let ChatOutputItem::Reasoning(reasoning) = &reloaded.items[0] else {
        panic!("expected reasoning item");
    };
    assert_eq!(
        reasoning.encrypted_content.as_deref(),
        Some("encrypted-continuation-e2e"),
        "reasoning continuation survives reload"
    );

    let ChatOutputItem::FunctionCall(call) = &reloaded.items[2] else {
        panic!("expected function call item");
    };
    assert_eq!(
        call.arguments, raw_arguments,
        "raw arguments reload byte-exact"
    );
    assert_eq!(call.call_id, "call_e2e");
    assert_eq!(call.item_id.as_deref(), Some("fc_item_e2e"));

    // Second request: same-origin conversion preserves the canonical structured
    // output alongside its deterministic projection so the request codec can
    // replay encrypted reasoning, item IDs, and byte-exact arguments.
    let chat_messages: Vec<querymt::chat::ChatMessage> = history
        .iter()
        .map(|m| {
            m.to_chat_message_with_output_target(
                Some(
                    &querymt_agent_core::model::OutputTarget::new(
                        "openai".to_string(),
                        "gpt-5".to_string(),
                    )
                    .with_protocol("responses")
                    .with_endpoint("https://api.openai.com/v1/responses"),
                ),
                None,
            )
            .unwrap()
        })
        .collect();

    // The canonical output survives to the second request: encrypted reasoning,
    // opaque/item IDs, and the original non-canonical arguments are all intact.
    let assistant_output = chat_messages[1]
        .output()
        .expect("exactly compatible target preserves canonical output");
    assert_eq!(assistant_output.items.len(), 3);
    assert_eq!(
        assistant_output
            .provenance
            .as_ref()
            .map(|provenance| provenance.endpoint.as_str()),
        Some("https://api.openai.com/v1/responses"),
        "native replay preserves provenance so provider codecs can gate on it"
    );
    let ChatOutputItem::Reasoning(reasoning) = &assistant_output.items[0] else {
        panic!("expected reasoning item");
    };
    assert_eq!(
        reasoning.encrypted_content.as_deref(),
        Some("encrypted-continuation-e2e"),
        "encrypted reasoning survives persist -> reload -> second request"
    );
    let ChatOutputItem::FunctionCall(call) = &assistant_output.items[2] else {
        panic!("expected function call item");
    };
    assert_eq!(
        call.arguments, raw_arguments,
        "raw arguments replay byte-exact on the second request"
    );
    assert_eq!(call.item_id.as_deref(), Some("fc_item_e2e"));
    // The portable projection is still present and consistent, so request
    // validation passes.
    assert_eq!(
        chat_messages[1].validate_output_consistency(),
        Ok(()),
        "projection stays consistent with the preserved output"
    );

    // The assistant turn projects its structured authority once (call/result
    // correlation preserved), without duplicating items.
    let calls = assistant_output.tool_calls().unwrap();
    assert_eq!(
        calls.len(),
        1,
        "call projected exactly once into the assistant turn"
    );
    assert_eq!(calls[0].id, "call_e2e");
    assert_eq!(calls[0].function.name, "lookup");

    // Each structured item projects exactly once: visible reasoning and message
    // text become portable input text, while the call stays canonical output.
    let projected = chat_messages[1].portable_input_parts();
    let text_parts: Vec<&str> = projected.iter().filter_map(|part| part.as_text()).collect();
    assert_eq!(
        text_parts
            .iter()
            .filter(|text| **text == "running lookup")
            .count(),
        1,
        "message text projected exactly once"
    );
    assert_eq!(
        assistant_output
            .function_calls()
            .filter(|call| call.arguments == raw_arguments)
            .count(),
        1,
        "call arguments stay canonical exactly once"
    );

    let tool_result = chat_messages[2]
        .portable_input_parts()
        .into_iter()
        .find_map(|part| match part {
            querymt::chat::ChatInputPart::ToolResult(result) => Some(result),
            _ => None,
        })
        .expect("tool result present");
    assert_eq!(tool_result.call_id, "call_e2e");

    // Same-origin replay retains the reasoning continuation, as one item.
    let reasoning_items = assistant_output
        .items
        .iter()
        .filter(|item| matches!(item, ChatOutputItem::Reasoning(_)))
        .count();
    assert_eq!(reasoning_items, 1, "reasoning projected once");

    // A different endpoint with the same provider/model must NOT receive native
    // state: only the portable projection is used.
    let cross_endpoint = history[1]
        .to_chat_message_with_output_target(
            Some(
                &querymt_agent_core::model::OutputTarget::new(
                    "openai".to_string(),
                    "gpt-5".to_string(),
                )
                .with_protocol("responses")
                .with_endpoint("https://evil.example/v1/responses"),
            ),
            None,
        )
        .unwrap();
    let cross_endpoint_output = cross_endpoint
        .output()
        .expect("cross-endpoint target keeps the portable projection");
    assert!(
        !cross_endpoint_output.requires_item_aware_fidelity(),
        "cross-endpoint target must not replay native continuation state"
    );

    // A different protocol with the same provider/model/endpoint must also be
    // treated as a portable projection.
    let cross_protocol = history[1]
        .to_chat_message_with_output_target(
            Some(
                &querymt_agent_core::model::OutputTarget::new(
                    "openai".to_string(),
                    "gpt-5".to_string(),
                )
                .with_protocol("chat_completions")
                .with_endpoint("https://api.openai.com/v1/responses"),
            ),
            None,
        )
        .unwrap();
    let cross_protocol_output = cross_protocol
        .output()
        .expect("cross-protocol target keeps the portable projection");
    assert!(
        !cross_protocol_output.requires_item_aware_fidelity(),
        "cross-protocol target must not replay native continuation state"
    );
}

/// Build the exact projection target identity matching [`origin_turn`]'s
/// recorded provenance (provider, protocol, model, endpoint).
fn origin_target(provider: &str, model: &str) -> querymt_agent_core::model::OutputTarget {
    querymt_agent_core::model::OutputTarget::new(provider.to_string(), model.to_string())
        .with_protocol("responses")
        .with_endpoint(format!("https://{provider}.invalid/v1/responses"))
}

/// Build a structured assistant turn for a specific origin (provider/model).
fn origin_turn(
    id: &str,
    session_id: &str,
    provider: &str,
    model: &str,
    call_id: &str,
) -> AgentMessage {
    use querymt::chat::{
        ChatFunctionCallItem, ChatMessageItem, ChatMessagePart, ChatOutput, ChatOutputItem,
        ChatOutputProvenance,
    };

    AgentMessage {
        id: id.to_string(),
        session_id: session_id.to_string(),
        role: ChatRole::Assistant,
        parts: vec![MessagePart::Output {
            output: ChatOutput {
                provenance: Some(ChatOutputProvenance {
                    provider: provider.to_string(),
                    protocol: "responses".to_string(),
                    model: model.to_string(),
                    endpoint: format!("https://{provider}.invalid/v1/responses"),
                }),
                items: vec![
                    ChatOutputItem::Reasoning(querymt::chat::ChatReasoningItem {
                        id: Some(format!("reasoning_{id}")),
                        summary: vec![querymt::chat::ChatReasoningPart::text(format!(
                            "{provider} visible summary"
                        ))],
                        content: Vec::new(),
                        encrypted_content: Some(format!("{provider}-encrypted-continuation")),
                        signature: Some(format!("{provider}-signature")),
                        status: None,
                        extensions: Default::default(),
                    }),
                    ChatOutputItem::Message(ChatMessageItem {
                        id: None,
                        role: ChatRole::Assistant,
                        phase: None,
                        status: None,
                        parts: vec![ChatMessagePart::Text {
                            text: format!("{provider} answer"),
                            annotations: Vec::new(),
                            extensions: Default::default(),
                        }],
                        extensions: Default::default(),
                    }),
                    ChatOutputItem::FunctionCall(ChatFunctionCallItem {
                        item_id: Some(format!("item_{call_id}")),
                        call_id: call_id.to_string(),
                        name: "lookup".into(),
                        arguments: "{\"query\":\"rust\"}".into(),
                        status: None,
                        extensions: Default::default(),
                    }),
                ],
                ..ChatOutput::default()
            },
        }],
        created_at: 0,
        parent_message_id: None,
        source_provider: Some(provider.to_string()),
        source_model: Some(model.to_string()),
    }
}

/// A conversation that moves A -> B -> A keeps native A state in storage, never
/// forwards it to B, and projects B turn portably on return. Projections never
/// mutate the stored originals.
#[tokio::test]
async fn a_b_a_replay_scopes_opaque_state_to_its_origin() {
    let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
    let session = storage
        .create_session(Some("source".to_string()), None, None, None)
        .await
        .unwrap();

    let a1 = origin_turn("a1", &session.public_id, "provider-a", "model-a", "call_a1");
    let b1 = origin_turn("b1", &session.public_id, "provider-b", "model-b", "call_b1");
    let a2 = origin_turn("a2", &session.public_id, "provider-a", "model-a", "call_a2");
    for message in [&a1, &b1, &a2] {
        storage
            .add_message(&session.public_id, message.clone())
            .await
            .unwrap();
    }

    let history = storage.get_history(&session.public_id).await.unwrap();
    assert_eq!(history.len(), 3);

    // Snapshot the stored originals to prove projection does not mutate them.
    let stored_before: Vec<String> = history
        .iter()
        .map(|m| serde_json::to_string(m).unwrap())
        .collect();

    // ── Send to B: A's opaque state must be excluded, B's own reasoning
    // signature (a same-origin provider-only signal) is retained. Full target
    // identity is required so endpoint/protocol are part of the decision.
    let to_b: Vec<_> = history
        .iter()
        .map(|m| {
            m.to_chat_message_with_output_target(
                Some(&origin_target("provider-b", "model-b")),
                None,
            )
            .unwrap()
        })
        .collect();
    let to_b_json = serde_json::to_string(&to_b).unwrap();
    assert!(
        !to_b_json.contains("provider-a-encrypted-continuation"),
        "A's encrypted continuation must never reach B"
    );
    assert!(
        !to_b_json.contains("provider-a-signature"),
        "A's reasoning signature must never reach B"
    );
    // A's visible/portable content still reaches B.
    assert!(to_b_json.contains("provider-a answer"));
    assert!(to_b_json.contains("provider-a visible summary"));
    // The portable projection keeps the call ID as the portable correlation key
    // between a call and its result, while provider-native item identity is
    // origin-scoped and never crosses to B.
    assert!(to_b_json.contains("rust"));
    assert!(
        to_b_json.contains("call_a1"),
        "portable call identity is retained for call/result correlation"
    );
    assert!(
        !to_b_json.contains("item_a1"),
        "native item identity is not portable to B"
    );
    // B's own turn keeps its native provider-only signature when the target is B.
    assert!(to_b_json.contains("provider-b-signature"));
    assert!(
        !to_b_json.contains("provider-a-encrypted-continuation"),
        "encrypted continuation is never portable content"
    );

    // ── Return to A: use validated native representations of A turns and
    // portable projections of B turns, in chronological order.
    let back_to_a: Vec<_> = history
        .iter()
        .map(|m| {
            m.to_chat_message_with_output_target(
                Some(&origin_target("provider-a", "model-a")),
                None,
            )
            .unwrap()
        })
        .collect();
    let back_json = serde_json::to_string(&back_to_a).unwrap();
    // Native A state is retained.
    assert!(back_json.contains("provider-a-signature"));
    // B is projected portably: visible content only, no B continuation state.
    assert!(back_json.contains("provider-b answer"));
    assert!(back_json.contains("provider-b visible summary"));
    assert!(
        !back_json.contains("provider-b-signature"),
        "B's provider-only signature must not be forwarded back to A"
    );
    // B's portable call identity survives for call/result correlation, but its
    // native item identity is not forwarded back to A.
    assert!(
        back_json.contains("call_b1"),
        "B's portable call identity survives projection back to A"
    );
    assert!(
        !back_json.contains("item_b1"),
        "B's native item identity is not forwarded back to A"
    );
    assert!(
        back_json.contains("call_a1"),
        "A's native call identity is retained for its own replay"
    );

    // Chronological order and call/result dependencies are preserved. Ordering
    // is checked via visible content so it does not depend on any provider's
    // native identifiers.
    let a1_pos = back_json.find("provider-a answer").unwrap();
    let b1_pos = back_json.find("provider-b answer").unwrap();
    let a2_pos = back_json.rfind("provider-a answer").unwrap();
    assert!(
        a1_pos < b1_pos && b1_pos < a2_pos,
        "chronological order holds"
    );

    // Stored originals are byte-identical and still hold the excluded
    // continuation state after projecting to other targets.
    let stored_after: Vec<String> = storage
        .get_history(&session.public_id)
        .await
        .unwrap()
        .iter()
        .map(|m| serde_json::to_string(m).unwrap())
        .collect();
    assert_eq!(
        stored_before, stored_after,
        "projection never mutates storage"
    );
    assert!(
        stored_after
            .join("\n")
            .contains("provider-a-encrypted-continuation"),
        "authorized storage retains A continuation for native replay"
    );
}

/// A structured A dependency group that is compacted away must never be
/// resurrected from storage or a hidden sidecar when the conversation later
/// returns to A.
#[tokio::test]
async fn a_b_a_replay_does_not_resurrect_compacted_group() {
    let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
    let session = storage
        .create_session(Some("source".to_string()), None, None, None)
        .await
        .unwrap();

    let a1 = origin_turn("a1", &session.public_id, "provider-a", "model-a", "call_a1");
    let b1 = origin_turn("b1", &session.public_id, "provider-b", "model-b", "call_b1");
    storage
        .add_message(&session.public_id, a1.clone())
        .await
        .unwrap();
    storage
        .add_message(&session.public_id, b1.clone())
        .await
        .unwrap();

    // Edit frontier removes the A group entirely (as compaction/replacement does).
    storage
        .delete_messages_after(&session.public_id, "a1")
        .await
        .unwrap();

    let history = storage.get_history(&session.public_id).await.unwrap();
    assert!(history.is_empty(), "compacted A group is gone from history");

    // No hidden sidecar: the structured payload cannot be found anywhere.
    let conn = storage.conn_for_test();
    let conn = conn.lock();
    let residue: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM message_parts WHERE content_json LIKE '%provider-a-encrypted-continuation%'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(residue, 0, "no sidecar restores excluded A state");
    drop(conn);

    // A return to A must not surface the removed group.
    let back_to_a: Vec<String> = history
        .iter()
        .map(|m| {
            m.to_chat_message_with_target(Some("provider-a"), Some("model-a"), None)
                .unwrap()
        })
        .map(|m| serde_json::to_string(&m).unwrap())
        .collect();
    let back_json = back_to_a.join("\n");
    assert!(!back_json.contains("provider-a-encrypted-continuation"));
    assert!(!back_json.contains("call_a1"));
}

#[test]
fn migration_0001_is_recorded() {
    let mut conn = Connection::open_in_memory().expect("in-memory db");
    apply_migrations(&mut conn).expect("apply migrations");

    let version: String = conn
        .query_row(
            "SELECT version FROM schema_migrations ORDER BY version LIMIT 1",
            [],
            |row| row.get(0),
        )
        .expect("query migration version");
    assert_eq!(version, "0001_initial_reset");
}

#[test]
fn migration_0023_persists_revert_workspace_provenance() {
    let mut conn = Connection::open_in_memory().expect("in-memory db");
    apply_migrations(&mut conn).expect("apply migrations");

    conn.execute(
        "INSERT INTO sessions (public_id, name, created_at, updated_at) \
         VALUES ('sess-1', 'session', '2026-01-15T00:00:00Z', '2026-01-15T00:00:00Z')",
        [],
    )
    .expect("insert session");
    conn.execute(
        "INSERT INTO revert_states (public_id, session_id, message_id, snapshot_id, \
         backend_id, workspace_root, created_at) \
         VALUES ('rev-1', (SELECT id FROM sessions WHERE public_id = 'sess-1'), \
         'msg-1', 'snap-1', 'git', '/tmp/workspaces/ws-1', '2026-01-15T00:00:01Z')",
        [],
    )
    .expect("insert revert frame with provenance");

    // Provenance survives the round trip so a same-workspace restart or
    // resume retains working undo history.
    let root: Option<String> = conn
        .query_row(
            "SELECT workspace_root FROM revert_states WHERE public_id = 'rev-1'",
            [],
            |row| row.get(0),
        )
        .expect("query provenance");
    assert_eq!(root.as_deref(), Some("/tmp/workspaces/ws-1"));
}

#[tokio::test]
async fn revert_state_snapshot_id_round_trips_through_sqlite() {
    use querymt_agent_core::session::domain::RevertState;
    use querymt_agent_core::snapshot_id::SnapshotId;

    let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
    let session = storage
        .create_session(None, None, None, None)
        .await
        .unwrap();
    let id = SnapshotId::from("0123456789abcdef0123456789abcdef01234567");
    storage
        .push_revert_state(
            &session.public_id,
            RevertState {
                public_id: "rev-typed".to_string(),
                session_id: session.public_id.clone(),
                message_id: "msg-1".to_string(),
                snapshot_id: id.clone(),
                backend_id: "git".to_string(),
                workspace_root: None,
                restore_failed: false,
                created_at: time::OffsetDateTime::now_utc(),
            },
        )
        .await
        .unwrap();

    let loaded = storage
        .peek_revert_state(&session.public_id)
        .await
        .unwrap()
        .expect("frame stored");
    assert_eq!(loaded.snapshot_id, id);

    // The column still holds the bare id, not a wrapped form.
    let conn = storage.conn_for_test();
    let raw: String = conn
        .lock()
        .query_row(
            "SELECT snapshot_id FROM revert_states WHERE public_id = 'rev-typed'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(raw, "0123456789abcdef0123456789abcdef01234567");
}

#[test]
fn migration_0002_drops_legacy_events_table() {
    let mut conn = Connection::open_in_memory().expect("in-memory db");
    apply_migrations(&mut conn).expect("apply migrations");

    let events_table_count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='events'",
            [],
            |row| row.get(0),
        )
        .expect("check events table");
    assert_eq!(
        events_table_count, 0,
        "legacy events table should be dropped"
    );

    // event_journal table should still exist
    let journal_table_count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='event_journal'",
            [],
            |row| row.get(0),
        )
        .expect("check event_journal table");
    assert_eq!(journal_table_count, 1, "event_journal table should exist");
}

#[test]
fn migration_0003_adds_message_source_columns() {
    let mut conn = Connection::open_in_memory().expect("in-memory db");
    apply_migrations(&mut conn).expect("apply migrations");

    let source_provider_count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM pragma_table_info('messages') WHERE name = 'source_provider'",
            [],
            |row| row.get(0),
        )
        .expect("check source_provider column");
    assert_eq!(
        source_provider_count, 1,
        "source_provider column should exist"
    );

    let source_model_count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM pragma_table_info('messages') WHERE name = 'source_model'",
            [],
            |row| row.get(0),
        )
        .expect("check source_model column");
    assert_eq!(source_model_count, 1, "source_model column should exist");
}

#[test]
fn migration_0004_adds_session_kind_column() {
    let mut conn = Connection::open_in_memory().expect("in-memory db");
    apply_migrations(&mut conn).expect("apply migrations");

    let mut stmt = conn
        .prepare("PRAGMA table_info(sessions)")
        .expect("table info query");
    let columns = stmt
        .query_map([], |row| row.get::<_, String>(1))
        .expect("load column names")
        .collect::<Result<Vec<_>, _>>()
        .expect("collect columns");

    assert!(columns.into_iter().any(|name| name == "session_kind"));
}

#[test]
fn migration_0012_adds_task_and_intent_revision_columns() {
    let mut conn = Connection::open_in_memory().expect("in-memory db");
    apply_migrations(&mut conn).expect("apply migrations");

    let recorded: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM schema_migrations WHERE version = '0012_task_and_intent_revisions'",
            [],
            |row| row.get(0),
        )
        .expect("query migration");
    assert_eq!(recorded, 1);

    let task_columns: Vec<String> = conn
        .prepare("PRAGMA table_info(tasks)")
        .expect("task columns")
        .query_map([], |row| row.get(1))
        .expect("query task columns")
        .collect::<Result<_, _>>()
        .expect("collect task columns");
    for expected in [
        "revision",
        "creation_key",
        "completion_evidence",
        "completed_at",
    ] {
        assert!(task_columns.iter().any(|column| column == expected));
    }

    let intent_columns: Vec<String> = conn
        .prepare("PRAGMA table_info(intent_snapshots)")
        .expect("intent columns")
        .query_map([], |row| row.get(1))
        .expect("query intent columns")
        .collect::<Result<_, _>>()
        .expect("collect intent columns");
    for expected in ["revision", "source", "source_ref"] {
        assert!(intent_columns.iter().any(|column| column == expected));
    }
}

#[test]
fn migration_0018_separates_protocol_task_ownership_and_approvals() {
    let mut conn = Connection::open_in_memory().expect("in-memory db");
    apply_migrations(&mut conn).expect("apply migrations");

    let recorded: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM schema_migrations WHERE version = '0018_dotagents_task_state'",
            [],
            |row| row.get(0),
        )
        .expect("query migration");
    assert_eq!(recorded, 1);

    conn.execute(
        "INSERT INTO dotagents_task_ownership (
            source_key, task_creation_key, schedule_creation_key, layer,
            canonical_workspace, task_id, fingerprint, created_at, updated_at
         ) VALUES (?1, ?2, ?3, 'workspace', '/workspace', 'nightly', 'fp-1', ?4, ?4)",
        rusqlite::params![
            "source-1",
            "task-key-1",
            "schedule-key-1",
            "2026-01-01T00:00:00Z"
        ],
    )
    .expect("insert protocol ownership");
    conn.execute(
        "INSERT INTO dotagents_task_approvals (
            canonical_workspace, task_id, fingerprint, decision, decided_at
         ) VALUES ('/workspace', 'nightly', 'fp-1', 'approve', '2026-01-01T00:00:00Z')",
        [],
    )
    .expect("insert fingerprint-bound approval");

    let owned: i64 = conn
        .query_row("SELECT COUNT(*) FROM dotagents_task_ownership", [], |row| {
            row.get(0)
        })
        .expect("count ownership rows");
    let approvals: i64 = conn
        .query_row("SELECT COUNT(*) FROM dotagents_task_approvals", [], |row| {
            row.get(0)
        })
        .expect("count approval rows");
    assert_eq!(owned, 1);
    assert_eq!(approvals, 1);

    conn.execute(
        "INSERT INTO sessions (public_id, created_at, updated_at)
         VALUES ('user-session', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
        [],
    )
    .expect("insert user session");
    let session_id = conn.last_insert_rowid();
    conn.execute(
        "INSERT INTO tasks (
            public_id, session_id, kind, status, created_at, updated_at
         ) VALUES ('user-task', ?1, 'recurring', 'active', ?2, ?2)",
        rusqlite::params![session_id, "2026-01-01T00:00:00Z"],
    )
    .expect("insert user task");
    let task_id = conn.last_insert_rowid();
    conn.execute(
        "INSERT INTO schedules (
            public_id, task_id, task_public_id, session_id, session_public_id,
            trigger_json, state, config_json, created_at, updated_at
         ) VALUES ('user-schedule', ?1, 'user-task', ?2, 'user-session',
                   '{\"type\":\"interval\",\"seconds\":60}', 'armed', '{}', ?3, ?3)",
        rusqlite::params![task_id, session_id, "2026-01-01T00:00:00Z"],
    )
    .expect("insert user schedule");

    // Existing schedules have no protocol ownership unless reconciliation links them.
    let unowned_schedules: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM schedules s
             LEFT JOIN dotagents_task_ownership o ON o.schedule_public_id = s.public_id
             WHERE o.source_key IS NULL",
            [],
            |row| row.get(0),
        )
        .expect("count user-created schedules");
    assert_eq!(unowned_schedules, 1);
}

#[test]
fn migration_0014_adds_session_control_tables() {
    let mut conn = Connection::open_in_memory().expect("in-memory db");
    apply_migrations(&mut conn).expect("apply migrations");

    for table in ["session_control_states", "session_mode_model_bindings"] {
        let count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
                [table],
                |row| row.get(0),
            )
            .expect("query control table");
        assert_eq!(count, 1, "missing {table}");
    }
}

#[tokio::test]
async fn delegate_assignments_are_read_only_revisioned_and_session_scoped() {
    use querymt_agent_core::delegation::model_overrides::DelegateModelOverride;
    use querymt_agent_core::session::error::SessionError;
    let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
    let first = storage
        .create_session(None, None, None, None)
        .await
        .unwrap();
    let second = storage
        .create_session(None, None, None, None)
        .await
        .unwrap();
    let original = storage
        .get_delegate_assignments(&first.public_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(original.revision, 0);
    assert!(original.overrides.is_empty());
    assert!(original.reasoning_overrides.is_empty());
    let rows = storage
        .conn_for_test()
        .lock()
        .query_row(
            "SELECT COUNT(*) FROM session_delegate_assignments",
            [],
            |row| row.get::<_, i64>(0),
        )
        .unwrap();
    assert_eq!(rows, 0, "read must not create assignment state");
    let model = DelegateModelOverride {
        model_id: "provider/model".into(),
        node_id: Some("mesh-node".into()),
    };
    let one = storage
        .set_delegate_assignment(&first.public_id, "coder", Some(model.clone()), Some(0))
        .await
        .unwrap();
    assert!(one.changed);
    assert_eq!(one.assignments.revision, 1);
    assert_eq!(one.assignments.overrides["coder"], model);
    let reasoning = storage
        .set_delegate_assignment_with_reasoning(
            &first.public_id,
            "coder",
            Some(model.clone()),
            Some(Some(
                querymt_agent_core::delegation::model_overrides::DelegateReasoningEffort::High,
            )),
            Some(1),
        )
        .await
        .unwrap();
    assert_eq!(reasoning.assignments.revision, 2);
    assert_eq!(
        reasoning.assignments.reasoning_overrides["coder"],
        querymt_agent_core::delegation::model_overrides::DelegateReasoningEffort::High
    );
    let noop = storage
        .set_delegate_assignment(&first.public_id, "coder", Some(model.clone()), Some(2))
        .await
        .unwrap();
    assert!(!noop.changed);
    assert_eq!(noop.assignments, reasoning.assignments);
    let stale = storage
        .set_delegate_assignment(&first.public_id, "coder", None, Some(0))
        .await
        .unwrap_err();
    assert!(matches!(
        stale,
        SessionError::DelegateAssignmentRevisionConflict {
            expected: 0,
            found: 2
        }
    ));
    let two = storage
        .set_delegate_assignment(&first.public_id, "reviewer", Some(model.clone()), None)
        .await
        .unwrap();
    assert_eq!(two.assignments.revision, 3);
    let cleared = storage
        .set_delegate_assignment_with_reasoning(
            &first.public_id,
            "coder",
            None,
            Some(None),
            Some(3),
        )
        .await
        .unwrap();
    assert_eq!(cleared.assignments.revision, 4);
    assert!(!cleared.assignments.overrides.contains_key("coder"));
    assert!(
        !cleared
            .assignments
            .reasoning_overrides
            .contains_key("coder")
    );
    let cleared_rows = storage
        .conn_for_test()
        .lock()
        .query_row(
            "SELECT COUNT(*) FROM session_delegate_assignment_overrides o
             JOIN sessions s ON s.id = o.session_id
             WHERE s.public_id = ?1 AND o.agent_id = 'coder'",
            [&first.public_id],
            |row| row.get::<_, i64>(0),
        )
        .unwrap();
    assert_eq!(cleared_rows, 0, "empty role overrides must delete the row");
    assert_eq!(cleared.assignments.overrides["reviewer"], model);
    assert!(
        storage
            .get_delegate_assignments(&second.public_id)
            .await
            .unwrap()
            .unwrap()
            .overrides
            .is_empty()
    );
    assert!(matches!(
        storage.get_delegate_assignments("missing").await,
        Err(SessionError::SessionNotFound(_))
    ));
    assert!(
        storage
            .set_delegate_assignment("missing", "coder", None, None)
            .await
            .is_err()
    );
    assert!(
        storage
            .set_delegate_assignment(&first.public_id, "", None, None)
            .await
            .is_err()
    );
    assert!(
        storage
            .set_delegate_assignment(&first.public_id, " coder ", Some(model.clone()), None)
            .await
            .is_err()
    );
    assert!(
        storage
            .set_delegate_assignment(
                &first.public_id,
                "coder",
                Some(DelegateModelOverride {
                    model_id: " provider/model ".into(),
                    node_id: None
                }),
                None
            )
            .await
            .is_err()
    );
    assert!(
        storage
            .set_delegate_assignment(
                &first.public_id,
                "coder",
                Some(DelegateModelOverride {
                    model_id: "provider/model".into(),
                    node_id: Some(" ".into())
                }),
                None
            )
            .await
            .is_err()
    );
    storage.delete_session(&first.public_id).await.unwrap();
    let count = storage
        .conn_for_test()
        .lock()
        .query_row(
            "SELECT COUNT(*) FROM session_delegate_assignments",
            [],
            |row| row.get::<_, i64>(0),
        )
        .unwrap();
    assert_eq!(count, 0, "deleting a parent cascades to assignments");
}

#[tokio::test]
async fn delegate_assignments_survive_reopen_and_detect_cross_connection_conflicts() {
    use querymt_agent_core::delegation::model_overrides::DelegateModelOverride;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sessions.db");
    let storage = SqliteStorage::connect(path.clone()).await.unwrap();
    let parent = storage
        .create_session(None, None, None, None)
        .await
        .unwrap();
    let model = DelegateModelOverride {
        model_id: "provider/retired-model".into(),
        node_id: Some("offline-node".into()),
    };
    storage
        .set_delegate_assignment(&parent.public_id, "coder", Some(model.clone()), Some(0))
        .await
        .unwrap();
    drop(storage);
    let first = SqliteStorage::connect(path.clone()).await.unwrap();
    let second = SqliteStorage::connect(path).await.unwrap();
    assert_eq!(
        first
            .get_delegate_assignments(&parent.public_id)
            .await
            .unwrap()
            .unwrap()
            .overrides["coder"],
        model
    );
    let noop = second
        .set_delegate_assignment(&parent.public_id, "coder", Some(model.clone()), None)
        .await
        .unwrap();
    assert!(!noop.changed, "cross-connection no-op must be explicit");
    assert_eq!(noop.assignments.revision, 1);
    let (a, b) = tokio::join!(
        first.set_delegate_assignment(&parent.public_id, "a", Some(model.clone()), Some(1)),
        second.set_delegate_assignment(&parent.public_id, "b", Some(model), Some(1)),
    );
    assert_ne!(
        a.is_ok(),
        b.is_ok(),
        "exactly one writer can consume revision 1"
    );
    let error = a.err().or_else(|| b.err()).unwrap();
    assert!(matches!(
        error,
        querymt_agent_core::session::error::SessionError::DelegateAssignmentRevisionConflict {
            expected: 1,
            found: 2
        }
    ));
    assert_eq!(
        first
            .get_delegate_assignments(&parent.public_id)
            .await
            .unwrap()
            .unwrap()
            .revision,
        2
    );
}

#[tokio::test]
async fn delegate_assignments_rollback_failed_writes_and_do_not_hide_corruption() {
    use querymt_agent_core::delegation::model_overrides::DelegateModelOverride;
    let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
    let parent = storage
        .create_session(None, None, None, None)
        .await
        .unwrap();
    let model = DelegateModelOverride {
        model_id: "provider/model".into(),
        node_id: None,
    };
    let before = storage
        .set_delegate_assignment(&parent.public_id, "coder", Some(model.clone()), None)
        .await
        .unwrap();
    storage
        .run_blocking(|conn| {
            conn.execute_batch(
        "CREATE TRIGGER reject_delegate_update BEFORE UPDATE ON session_delegate_assignments
         BEGIN SELECT RAISE(ABORT, 'rejected update'); END;"
    )
        })
        .await
        .unwrap();
    assert!(
        storage
            .set_delegate_assignment(&parent.public_id, "reviewer", Some(model), Some(1))
            .await
            .is_err()
    );
    assert_eq!(
        storage
            .get_delegate_assignments(&parent.public_id)
            .await
            .unwrap()
            .unwrap(),
        before.assignments
    );
    storage
        .run_blocking(|conn| {
            conn.execute_batch(
                "DROP TRIGGER reject_delegate_update;
         PRAGMA ignore_check_constraints = ON;
         INSERT INTO session_delegate_assignment_overrides
           (session_id, agent_id, model_id, provider_node_id, reasoning_effort)
         SELECT id, 'broken', NULL, NULL, NULL
         FROM sessions WHERE public_id = (SELECT public_id FROM sessions LIMIT 1);
         PRAGMA ignore_check_constraints = OFF;",
            )
        })
        .await
        .unwrap();
    assert!(
        storage
            .get_delegate_assignments(&parent.public_id)
            .await
            .is_err(),
        "empty corrupt rows must not be displayed as inheritance"
    );
    storage
        .run_blocking(|conn| {
            conn.execute_batch(
                "PRAGMA ignore_check_constraints = ON;
                 UPDATE session_delegate_assignment_overrides
                 SET reasoning_effort = 'invalid' WHERE agent_id = 'broken';
                 PRAGMA ignore_check_constraints = OFF;",
            )
        })
        .await
        .unwrap();
    assert!(
        storage
            .get_delegate_assignments(&parent.public_id)
            .await
            .is_err(),
        "invalid reasoning values must not be displayed as inheritance"
    );
}

#[tokio::test]
async fn delegate_assignments_user_forks_inherit_but_delegate_children_do_not() {
    let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
    let parent = storage
        .create_session(None, None, None, None)
        .await
        .unwrap();
    let model = querymt_agent_core::delegation::model_overrides::DelegateModelOverride {
        model_id: "provider/model".into(),
        node_id: None,
    };
    storage
        .set_delegate_assignment_with_reasoning(
            &parent.public_id,
            "coder",
            Some(model.clone()),
            Some(Some(
                querymt_agent_core::delegation::model_overrides::DelegateReasoningEffort::Low,
            )),
            None,
        )
        .await
        .unwrap();
    storage
        .add_message(
            &parent.public_id,
            AgentMessage {
                id: "fork-point".into(),
                session_id: parent.public_id.clone(),
                role: ChatRole::User,
                parts: vec![MessagePart::Prompt {
                    blocks: vec![ContentBlock::Text(TextContent::new("task"))],
                }],
                created_at: 1,
                parent_message_id: None,
                source_provider: None,
                source_model: None,
            },
        )
        .await
        .unwrap();
    let fork = storage
        .fork_session(&parent.public_id, "fork-point", ForkOrigin::User)
        .await
        .unwrap();
    let child = storage
        .fork_session(&parent.public_id, "fork-point", ForkOrigin::Delegation)
        .await
        .unwrap();
    assert_eq!(
        storage
            .get_delegate_assignments(&fork)
            .await
            .unwrap()
            .unwrap()
            .overrides["coder"],
        model
    );
    assert_eq!(
        storage
            .get_delegate_assignments(&fork)
            .await
            .unwrap()
            .unwrap()
            .reasoning_overrides["coder"],
        querymt_agent_core::delegation::model_overrides::DelegateReasoningEffort::Low
    );
    assert!(
        storage
            .get_delegate_assignments(&child)
            .await
            .unwrap()
            .unwrap()
            .overrides
            .is_empty()
    );
    storage
        .set_delegate_assignment(&fork, "coder", None, Some(0))
        .await
        .unwrap();
    assert_eq!(
        storage
            .get_delegate_assignments(&parent.public_id)
            .await
            .unwrap()
            .unwrap()
            .overrides["coder"],
        model
    );
}

#[test]
fn delegate_assignment_migration_creates_normalized_schema_and_preserves_sessions() {
    let mut conn = Connection::open_in_memory().unwrap();
    conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
    // Model an upgrade from main's prior schema rather than only testing fresh databases.
    for migration in MIGRATIONS
        .iter()
        .filter(|m| m.version != "0017_delegate_assignments")
    {
        migration.apply_raw(&mut conn).unwrap();
    }
    conn.execute("INSERT INTO sessions (public_id, name, created_at, updated_at) VALUES ('existing', 'Keep me', '2026-09-07T00:00:00Z', '2026-09-07T00:00:00Z')", []).unwrap();
    let migration = MIGRATIONS
        .iter()
        .find(|m| m.version == "0017_delegate_assignments")
        .unwrap();
    migration.apply_raw(&mut conn).unwrap();
    migration.apply_raw(&mut conn).unwrap();

    for (table, expected_columns) in [
        (
            "session_delegate_assignments",
            vec!["session_id", "revision"],
        ),
        (
            "session_delegate_assignment_overrides",
            vec![
                "session_id",
                "agent_id",
                "model_id",
                "provider_node_id",
                "reasoning_effort",
            ],
        ),
    ] {
        let mut stmt = conn
            .prepare(&format!("PRAGMA table_info({table})"))
            .unwrap();
        let columns = stmt
            .query_map([], |row| row.get::<_, String>(1))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(columns, expected_columns, "unexpected schema for {table}");
    }

    let name: String = conn
        .query_row(
            "SELECT name FROM sessions WHERE public_id = 'existing'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(name, "Keep me");
    conn.execute(
        "INSERT INTO session_delegate_assignments (session_id, revision)
         SELECT id, 0 FROM sessions WHERE public_id = 'existing'",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO session_delegate_assignment_overrides
         (session_id, agent_id, model_id, provider_node_id, reasoning_effort)
         SELECT id, 'reasoner', NULL, NULL, 'high' FROM sessions WHERE public_id = 'existing'",
        [],
    )
    .unwrap();
    let reasoning_only: (Option<String>, String) = conn
        .query_row(
            "SELECT model_id, reasoning_effort FROM session_delegate_assignment_overrides
             WHERE agent_id = 'reasoner'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(reasoning_only, (None, "high".into()));
    assert!(
        conn.execute(
            "INSERT INTO session_delegate_assignment_overrides
             (session_id, agent_id, model_id, provider_node_id, reasoning_effort)
             SELECT id, 'invalid', NULL, NULL, 'extreme' FROM sessions WHERE public_id = 'existing'",
            [],
        )
        .is_err(),
        "invalid reasoning values must fail the schema constraint"
    );
    assert!(
        conn.execute(
            "INSERT INTO session_delegate_assignment_overrides
             (session_id, agent_id, model_id, provider_node_id, reasoning_effort)
             SELECT id, 'empty', NULL, NULL, NULL FROM sessions WHERE public_id = 'existing'",
            [],
        )
        .is_err(),
        "empty role rows must fail the schema constraint"
    );

    conn.execute("DELETE FROM sessions WHERE public_id = 'existing'", [])
        .unwrap();
    for table in [
        "session_delegate_assignments",
        "session_delegate_assignment_overrides",
    ] {
        let count: i64 = conn
            .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(
            count, 0,
            "deleting the session must cascade through {table}"
        );
    }
}

#[tokio::test]
async fn session_control_commit_is_revisioned_and_session_scoped() {
    let storage = SqliteStorage::connect(":memory:".into())
        .await
        .expect("in-memory storage");
    let first = storage
        .create_session(None, None, None, None)
        .await
        .expect("first session");
    let second = storage
        .create_session(None, None, None, None)
        .await
        .expect("second session");
    let config = storage
        .create_or_get_llm_config(&LLMParams::new().provider("mock").model("model-a"))
        .await
        .expect("LLM config");
    for session in [&first, &second] {
        storage
            .set_session_llm_config(&session.public_id, config.id)
            .await
            .expect("bind LLM config");
    }
    let binding = SessionModelBinding {
        model_id: "mock/model-a".to_string(),
        provider: "mock".to_string(),
        model: "model-a".to_string(),
        llm_config_id: config.id,
        provider_node_id: None,
    };
    let state = SessionControlState {
        revision: 1,
        active_mode: AgentMode::Build,
        reasoning_effort: None,
        effective_model: binding.clone(),
        mode_models: HashMap::from([
            ("build".to_string(), binding.clone()),
            ("plan".to_string(), binding),
        ]),
    };
    storage
        .commit_session_control(&first.public_id, 0, &state)
        .await
        .expect("commit first state");
    assert!(
        storage
            .get_session_control(&second.public_id)
            .await
            .unwrap()
            .is_none()
    );

    let stale = storage
        .commit_session_control(&first.public_id, 0, &state)
        .await
        .expect_err("stale revision must fail");
    assert!(matches!(
        stale,
        querymt_agent_core::session::error::SessionError::SessionControlRevisionConflict {
            expected: 0,
            found: 1
        }
    ));
}

#[tokio::test]
async fn set_session_llm_config_rejects_changes_after_control_initialization() {
    let storage = SqliteStorage::connect(":memory:".into())
        .await
        .expect("in-memory storage");
    let session = storage
        .create_session(None, None, None, None)
        .await
        .expect("session");
    let config_a = storage
        .create_or_get_llm_config(&LLMParams::new().provider("mock").model("model-a"))
        .await
        .expect("config A");
    let config_b = storage
        .create_or_get_llm_config(&LLMParams::new().provider("mock").model("model-b"))
        .await
        .expect("config B");
    storage
        .set_session_llm_config(&session.public_id, config_a.id)
        .await
        .expect("initialize config");
    let binding = SessionModelBinding {
        model_id: "mock/model-a".to_string(),
        provider: "mock".to_string(),
        model: "model-a".to_string(),
        llm_config_id: config_a.id,
        provider_node_id: None,
    };
    storage
        .commit_session_control(
            &session.public_id,
            0,
            &SessionControlState {
                revision: 1,
                active_mode: AgentMode::Build,
                reasoning_effort: None,
                effective_model: binding.clone(),
                mode_models: HashMap::from([("build".to_string(), binding)]),
            },
        )
        .await
        .expect("initialize control state");

    let error = storage
        .set_session_llm_config(&session.public_id, config_b.id)
        .await
        .expect_err("direct config changes must be rejected after control initialization");
    assert!(error.to_string().contains("session control"));
    assert_eq!(
        storage
            .get_session(&session.public_id)
            .await
            .unwrap()
            .unwrap()
            .llm_config_id,
        Some(config_a.id)
    );
}

#[tokio::test]
async fn fork_copies_session_control_bindings_independently() {
    use querymt::chat::ChatRole;
    use querymt_agent_core::model::{AgentMessage, MessagePart};

    let storage = SqliteStorage::connect(":memory:".into())
        .await
        .expect("in-memory storage");
    let source = storage
        .create_session(None, None, None, None)
        .await
        .expect("source session");
    let config = storage
        .create_or_get_llm_config(&LLMParams::new().provider("mock").model("source-model"))
        .await
        .expect("source config");
    storage
        .set_session_llm_config(&source.public_id, config.id)
        .await
        .expect("bind source config");
    let mut message = AgentMessage::new(source.public_id.clone(), ChatRole::User);
    message.parts.push(MessagePart::Text {
        content: "fork here".to_string(),
    });
    let message_id = message.id.clone();
    storage
        .add_message(&source.public_id, message)
        .await
        .expect("source message");

    let binding = SessionModelBinding {
        model_id: "mock/source-model".to_string(),
        provider: "mock".to_string(),
        model: "source-model".to_string(),
        llm_config_id: config.id,
        provider_node_id: None,
    };
    let source_state = SessionControlState {
        revision: 1,
        active_mode: AgentMode::Plan,
        reasoning_effort: None,
        effective_model: binding.clone(),
        mode_models: HashMap::from([("plan".to_string(), binding)]),
    };
    storage
        .commit_session_control(&source.public_id, 0, &source_state)
        .await
        .expect("source control state");

    let fork_id = storage
        .fork_session(&source.public_id, &message_id, ForkOrigin::User)
        .await
        .expect("fork session");
    let fork_state = storage
        .get_session_control(&fork_id)
        .await
        .expect("load fork control")
        .expect("fork control exists");
    assert_eq!(fork_state, source_state);

    let mut changed_fork = fork_state;
    changed_fork.revision += 1;
    changed_fork.active_mode = AgentMode::Build;
    storage
        .commit_session_control(&fork_id, 1, &changed_fork)
        .await
        .expect("change fork control");
    assert_eq!(
        storage
            .get_session_control(&source.public_id)
            .await
            .unwrap()
            .unwrap()
            .active_mode,
        AgentMode::Plan
    );
}

#[test]
fn migrations_are_idempotent() {
    let mut conn = Connection::open_in_memory().expect("in-memory db");
    apply_migrations(&mut conn).expect("first migration run");
    let count_after_first: i64 = conn
        .query_row("SELECT COUNT(*) FROM schema_migrations", [], |row| {
            row.get(0)
        })
        .expect("count migration rows");

    apply_migrations(&mut conn).expect("second migration run");
    let count_after_second: i64 = conn
        .query_row("SELECT COUNT(*) FROM schema_migrations", [], |row| {
            row.get(0)
        })
        .expect("count migration rows");

    assert_eq!(count_after_first, MIGRATIONS.len() as i64);
    assert_eq!(count_after_first, count_after_second);
}

/// `apply_migrations` keys on the full version string and records it with
/// `INSERT OR IGNORE`. Two entries sharing a string would both run on a fresh
/// database, but the second would be silently skipped on any database that
/// already applied the first. Numeric prefixes may repeat across branches
/// (different full names are fine); full strings must not.
#[test]
fn migration_versions_are_unique_and_well_formed() {
    let mut seen = std::collections::HashSet::new();
    for migration in MIGRATIONS {
        let version = migration.version;
        assert!(
            seen.insert(version),
            "duplicate migration version `{version}`: a duplicate is silently skipped on \
             databases that already applied it"
        );

        let (number, name) = version
            .split_once('_')
            .unwrap_or_else(|| panic!("migration version `{version}` must be `NNNN_name`"));
        assert!(
            number.len() == 4 && number.bytes().all(|b| b.is_ascii_digit()),
            "migration version `{version}` must start with a four-digit number"
        );
        assert!(
            !name.is_empty()
                && name
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'),
            "migration version `{version}` name must be non-empty lowercase snake_case"
        );
    }
}

#[tokio::test]
async fn session_lifecycle_migration_upgrades_legacy_database_without_backfill() {
    let db = tempfile::NamedTempFile::new().unwrap();
    let mut conn = Connection::open(db.path()).unwrap();
    conn.execute_batch(
        "PRAGMA foreign_keys = ON;
         CREATE TABLE schema_migrations (
             version TEXT PRIMARY KEY,
             applied_at INTEGER NOT NULL
         );",
    )
    .unwrap();

    // Model the previous schema by applying and recording every migration except lifecycle.
    for migration in MIGRATIONS
        .iter()
        .filter(|migration| migration.version != "0022_session_lifecycle")
    {
        migration.apply_raw(&mut conn).unwrap();
        conn.execute(
            "INSERT INTO schema_migrations (version, applied_at) VALUES (?1, 0)",
            [migration.version],
        )
        .unwrap();
    }

    let lifecycle_table_exists: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'session_lifecycle')",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(
        lifecycle_table_exists,
        "migration 0001 initializes the current schema"
    );
    conn.execute_batch("DROP TABLE session_lifecycle;").unwrap();
    let lifecycle_table_exists: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'session_lifecycle')",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(
        !lifecycle_table_exists,
        "fixture must predate lifecycle support"
    );

    conn.execute(
        "INSERT INTO sessions (public_id, name, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4)",
        rusqlite::params![
            "pre-lifecycle-session",
            "Legacy session",
            "2026-01-01T00:00:00Z",
            "2026-01-02T00:00:00Z"
        ],
    )
    .unwrap();
    drop(conn);

    let storage = SqliteStorage::connect(db.path().to_path_buf())
        .await
        .unwrap();
    {
        let conn = storage.conn_for_test();
        let conn = conn.lock();
        let lifecycle_table_exists: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'session_lifecycle')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(lifecycle_table_exists, "connection applies migration 0022");
        let lifecycle_rows: i64 = conn
            .query_row("SELECT COUNT(*) FROM session_lifecycle", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(lifecycle_rows, 0, "legacy sessions are not backfilled");
        let legacy_row: (String, String, String, String) = conn
            .query_row(
                "SELECT public_id, name, created_at, updated_at FROM sessions WHERE public_id = ?1",
                ["pre-lifecycle-session"],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .unwrap();
        assert_eq!(
            legacy_row,
            (
                "pre-lifecycle-session".into(),
                "Legacy session".into(),
                "2026-01-01T00:00:00Z".into(),
                "2026-01-02T00:00:00Z".into(),
            )
        );
    }

    let session = storage
        .get_session("pre-lifecycle-session")
        .await
        .unwrap()
        .expect("pre-existing session survives the lifecycle migration");
    assert_eq!(session.public_id, "pre-lifecycle-session");
    assert_eq!(session.name.as_deref(), Some("Legacy session"));

    let lifecycle = storage
        .get_session_lifecycle(&session.public_id)
        .await
        .unwrap();
    assert!(!lifecycle.resolved);
    assert!(!lifecycle.archived);
    assert_eq!(lifecycle.resolved_at, None);
    assert_eq!(lifecycle.archived_at, None);
}

#[test]
fn workspace_archival_migration_preserves_bindings_and_results() {
    let mut conn = Connection::open_in_memory().unwrap();
    conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
    apply_migrations(&mut conn).unwrap();
    conn.execute_batch("DROP TABLE workspace_results; DROP TABLE workspaces;")
        .unwrap();
    let old = crate::session::schema::WORKSPACE_TABLES_DDL
        .replace("'missing', 'archived',", "'missing',");
    conn.execute_batch(&old).unwrap();
    conn.execute_batch("INSERT INTO sessions(public_id, created_at, updated_at) VALUES('owner', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');
        INSERT INTO workspaces(public_id, common_dir, origin_path, project_name, checkout_path, branch, execution, baseline_mode, lifecycle, owner_session_id, created_at, updated_at)
        VALUES('parent', '/repo/.git', '/repo', 'repo', '/wt/parent', 'qmt/parent', 'worktree', 'commit', 'ready', 'owner', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');
        INSERT INTO workspaces(public_id, common_dir, origin_path, project_name, checkout_path, branch, execution, baseline_mode, lifecycle, parent_workspace_id, created_at, updated_at)
        VALUES('child', '/repo/.git', '/repo', 'repo', '/wt/child', 'qmt/child', 'worktree', 'commit', 'ready', 'parent', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');
        INSERT INTO workspace_results(workspace_public_id, baseline_commit, result_ref, captured_at) VALUES('child', 'base', 'refs/qmt/results/child/test', '2026-01-01T00:00:00Z');").unwrap();
    let migration = MIGRATIONS
        .iter()
        .find(|m| m.version == "0025_workspace_archival")
        .unwrap();
    migration.apply_raw(&mut conn).unwrap();
    migration.apply_raw(&mut conn).unwrap();
    conn.execute(
        "UPDATE workspaces SET lifecycle = 'archived' WHERE public_id = 'parent'",
        [],
    )
    .unwrap();
    let preserved: (String, String, i64) = conn.query_row("SELECT owner_session_id, (SELECT parent_workspace_id FROM workspaces WHERE public_id = 'child'), (SELECT count(*) FROM workspace_results) FROM workspaces WHERE public_id = 'parent'", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap();
    assert_eq!(preserved, ("owner".into(), "parent".into(), 1));
    let violations: i64 = conn
        .query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(violations, 0);
    assert!(
        conn.pragma_query_value(None, "foreign_keys", |r| r.get::<_, bool>(0))
            .unwrap()
    );
}

/// The archival rebuild copies by column name, so an old table carrying an
/// additive column (added later by an `ALTER TABLE` helper, hence last in
/// the old table but absent from the rebuild statement) keeps that column's
/// data instead of misaligning or dropping it.
#[test]
fn workspace_archival_migration_preserves_additive_columns() {
    let mut conn = Connection::open_in_memory().unwrap();
    conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
    apply_migrations(&mut conn).unwrap();
    conn.execute_batch("DROP TABLE workspace_results; DROP TABLE workspaces;")
        .unwrap();
    let old = crate::session::schema::WORKSPACE_TABLES_DDL
        .replace("'missing', 'archived',", "'missing',");
    conn.execute_batch(&old).unwrap();
    crate::session::schema::ensure_workspace_provisioning_columns(&mut conn).unwrap();
    conn.execute_batch(
        "INSERT INTO workspaces(public_id, common_dir, origin_path, project_name, checkout_path, branch, execution, baseline_mode, lifecycle, requested_base_ref, operation_id, provisioning_phase, created_at, updated_at)
         VALUES('w', '/repo/.git', '/repo', 'repo', '/wt/w', 'qmt/w', 'worktree', 'commit', 'ready', 'v1.2', 'op-1', 'intent_persisted', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');",
    )
    .unwrap();

    let migration = MIGRATIONS
        .iter()
        .find(|m| m.version == "0025_workspace_archival")
        .unwrap();
    migration.apply_raw(&mut conn).unwrap();

    let row: (String, String, String, String) = conn
        .query_row(
            "SELECT branch, requested_base_ref, operation_id, provisioning_phase FROM workspaces WHERE public_id = 'w'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap();
    assert_eq!(
        row,
        (
            "qmt/w".into(),
            "v1.2".into(),
            "op-1".into(),
            "intent_persisted".into()
        )
    );
    // The rebuilt table now accepts the new lifecycle value.
    conn.execute(
        "UPDATE workspaces SET lifecycle = 'archived' WHERE public_id = 'w'",
        [],
    )
    .unwrap();
}

#[test]
fn workspace_source_cwd_migration_backfills_existing_rows() {
    let mut conn = Connection::open_in_memory().unwrap();
    conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
    apply_migrations(&mut conn).unwrap();
    // Model a database from before the column existed.
    conn.execute_batch("ALTER TABLE workspaces DROP COLUMN source_cwd;")
        .unwrap();
    conn.execute_batch(
        "INSERT INTO workspaces(public_id, common_dir, origin_path, project_name, checkout_path, branch, relative_cwd, execution, baseline_mode, lifecycle, created_at, updated_at)
         VALUES('w-sub', '/repo/.git', '/repo/', 'repo', '/wt/w-sub', 'qmt/w-sub', 'crates/agent', 'worktree', 'commit', 'archived', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z'),
                ('w-root', '/repo/.git', '/repo', 'repo', '/wt/w-root', 'qmt/w-root', '', 'worktree', 'commit', 'removed', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');",
    )
    .unwrap();

    let migration = MIGRATIONS
        .iter()
        .find(|m| m.version == "0029_workspace_source_cwd")
        .unwrap();
    migration.apply_raw(&mut conn).unwrap();

    fn source_cwd(conn: &Connection, id: &str) -> String {
        conn.query_row(
            "SELECT source_cwd FROM workspaces WHERE public_id = ?1",
            [id],
            |r| r.get(0),
        )
        .unwrap()
    }
    assert_eq!(source_cwd(&conn, "w-sub"), "/repo/crates/agent");
    assert_eq!(source_cwd(&conn, "w-root"), "/repo");

    // Re-running never overwrites a stored value.
    conn.execute(
        "UPDATE workspaces SET source_cwd = '/elsewhere' WHERE public_id = 'w-root'",
        [],
    )
    .unwrap();
    migration.apply_raw(&mut conn).unwrap();
    assert_eq!(source_cwd(&conn, "w-root"), "/elsewhere");
}

#[test]
fn workspace_handoff_migration_upgrades_existing_database() {
    let mut conn = Connection::open_in_memory().unwrap();
    conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
    apply_migrations(&mut conn).unwrap();
    // Model a database from before handoff existed.
    conn.execute_batch(
        "DROP TABLE workspace_handoffs; ALTER TABLE workspaces DROP COLUMN handed_off_to;
         INSERT INTO workspaces(public_id, common_dir, origin_path, project_name, checkout_path, branch, relative_cwd, execution, baseline_mode, lifecycle, created_at, updated_at, source_cwd)
         VALUES('w-1', '/repo/.git', '/repo', 'repo', '/wt/w-1', 'qmt/w-1', '', 'worktree', 'commit', 'ready', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', '/repo');",
    )
    .unwrap();

    let migration = MIGRATIONS
        .iter()
        .find(|m| m.version == "0030_workspace_handoff")
        .unwrap();
    migration.apply_raw(&mut conn).unwrap();
    // Idempotent for fresh installs and reruns.
    migration.apply_raw(&mut conn).unwrap();

    let handed_off: Option<String> = conn
        .query_row(
            "SELECT handed_off_to FROM workspaces WHERE public_id = 'w-1'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(handed_off, None, "existing rows keep no handoff target");
    let markers: i64 = conn
        .query_row("SELECT count(*) FROM workspace_handoffs", [], |r| r.get(0))
        .unwrap();
    assert_eq!(markers, 0);
}

#[test]
fn worktree_workspace_migration_upgrades_existing_database() {
    let mut conn = Connection::open_in_memory().unwrap();
    conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
    // Model an upgrade from the pre-worktree schema: everything except 0022.
    for migration in MIGRATIONS
        .iter()
        .filter(|m| m.version != "0022_worktree_workspaces")
    {
        migration.apply_raw(&mut conn).unwrap();
    }

    // Existing local session with no workspace association.
    conn.execute(
        "INSERT INTO sessions (public_id, name, cwd, created_at, updated_at) \
         VALUES ('legacy-sess', 'Keep me', '/repo', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
        [],
    )
    .unwrap();

    let migration = MIGRATIONS
        .iter()
        .find(|m| m.version == "0022_worktree_workspaces")
        .unwrap();
    migration.apply_raw(&mut conn).unwrap();
    // Idempotent on re-run.
    migration.apply_raw(&mut conn).unwrap();
    // The tables were recreated above, so re-apply the later column too.
    schema_ensure_source_cwd(&mut conn);

    // Registry and result tables exist with the expected columns.
    for (table, expected_columns) in [
        (
            "workspaces",
            vec![
                "id",
                "public_id",
                "common_dir",
                "origin_path",
                "project_name",
                "checkout_path",
                "branch",
                "relative_cwd",
                "execution",
                "baseline_mode",
                "source_head",
                "baseline_commit",
                "lifecycle",
                "owner_session_id",
                "parent_workspace_id",
                "parent_session_id",
                "delegation_id",
                "delegation_batch_id",
                "last_error",
                "created_at",
                "updated_at",
                "requested_base_ref",
                "operation_id",
                "provisioning_phase",
                "source_cwd",
                "handed_off_to",
            ],
        ),
        (
            "workspace_results",
            vec![
                "id",
                "workspace_public_id",
                "baseline_commit",
                "result_commit",
                "result_ref",
                "verification",
                "captured_at",
                "captured_head",
                "delegation_id",
            ],
        ),
    ] {
        let mut stmt = conn
            .prepare(&format!("PRAGMA table_info({table})"))
            .unwrap();
        let columns = stmt
            .query_map([], |row| row.get::<_, String>(1))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(columns, expected_columns, "unexpected schema for {table}");
    }

    // Legacy sessions are untouched and unassociated.
    let (name, count): (String, i64) = conn
        .query_row(
            "SELECT s.name, (SELECT COUNT(*) FROM workspaces) FROM sessions s \
             WHERE s.public_id = 'legacy-sess'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(name, "Keep me");
    assert_eq!(count, 0, "no workspaces exist after upgrade");

    // Owner uniqueness is enforced by the partial unique index.
    conn.execute(
        "INSERT INTO workspaces (public_id, common_dir, origin_path, project_name, \
         checkout_path, branch, relative_cwd, execution, baseline_mode, lifecycle, \
         owner_session_id, created_at, updated_at) \
         VALUES ('ws-1', '/r/.git', '/r', 'r', '/wt/1', 'qmt/workspace/ws-1', '', \
         'worktree', 'commit', 'ready', 'legacy-sess', \
         '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
        [],
    )
    .unwrap();
    let dup_owner = conn.execute(
        "INSERT INTO workspaces (public_id, common_dir, origin_path, project_name, \
         checkout_path, branch, relative_cwd, execution, baseline_mode, lifecycle, \
         owner_session_id, created_at, updated_at) \
         VALUES ('ws-2', '/r/.git', '/r', 'r', '/wt/2', 'qmt/workspace/ws-2', '', \
         'worktree', 'commit', 'ready', 'legacy-sess', \
         '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
        [],
    );
    assert!(dup_owner.is_err(), "a session may own only one workspace");

    // Checkout paths are never reused.
    let dup_checkout = conn.execute(
        "INSERT INTO workspaces (public_id, common_dir, origin_path, project_name, \
         checkout_path, branch, relative_cwd, execution, baseline_mode, lifecycle, \
         created_at, updated_at) \
         VALUES ('ws-3', '/r/.git', '/r', 'r', '/wt/1', 'qmt/workspace/ws-3', '', \
         'worktree', 'commit', 'provisioning', \
         '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
        [],
    );
    assert!(dup_checkout.is_err(), "checkout paths are never reused");
}

/// The 0027 provisioning-intent migration upgrades an existing database:
/// the replayable provisioning inputs (requested ref, operation id, phase)
/// are added idempotently, pre-existing rows are preserved, and a true
/// first intent (no baseline) round-trips through the repository without a
/// fabricated capture.
#[tokio::test]
async fn provisioning_intent_migration_upgrades_existing_database() {
    let mut conn = Connection::open_in_memory().unwrap();
    conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
    // Model an upgrade from the pre-0027 schema: run every migration, then
    // recreate the workspace tables in their pre-0027 shape (the shared DDL
    // predates the new columns), so only 0027 has to add them.
    for migration in MIGRATIONS.iter().filter(|m| {
        m.version != "0027_workspace_provisioning_intent" && m.version != "0022_worktree_workspaces"
    }) {
        migration.apply_raw(&mut conn).unwrap();
    }
    conn.execute_batch("DROP TABLE workspace_results; DROP TABLE workspaces;")
        .unwrap();
    conn.execute_batch(crate::session::schema::WORKSPACE_TABLES_DDL)
        .unwrap();

    // A workspace provisioned by the older binary: no replay inputs.
    conn.execute_batch(
        "INSERT INTO workspaces(public_id, common_dir, origin_path, project_name, \
         checkout_path, branch, relative_cwd, execution, baseline_mode, lifecycle, \
         created_at, updated_at) \
         VALUES('pre-27', '/repo/.git', '/repo', 'repo', '/wt/pre-27', 'qmt/pre-27', '', \
         'worktree', 'current_working_tree', 'provisioning', \
         '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');",
    )
    .unwrap();

    let migration = MIGRATIONS
        .iter()
        .find(|m| m.version == "0027_workspace_provisioning_intent")
        .unwrap();
    migration.apply_raw(&mut conn).unwrap();
    // Idempotent on re-run.
    migration.apply_raw(&mut conn).unwrap();
    // The tables were recreated from the shared DDL above, so bring in the
    // later `source_cwd` column the repository now reads.
    schema_ensure_source_cwd(&mut conn);

    {
        let mut stmt = conn.prepare("PRAGMA table_info(workspaces)").unwrap();
        let columns = stmt
            .query_map([], |row| row.get::<_, String>(1))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        for expected in ["requested_base_ref", "operation_id", "provisioning_phase"] {
            assert!(
                columns.iter().any(|c| c == expected),
                "missing column {expected} after upgrade"
            );
        }
    }

    // The pre-migration row survives with NULL replay inputs.
    use querymt_agent_core::worktree::repository::WorkspaceRepository as _;
    let store = crate::repo_workspace::SqliteWorkspaceRepository::new(std::sync::Arc::new(
        parking_lot::Mutex::new(conn),
    ));
    let id = querymt_agent_core::worktree::domain::WorkspaceId::from_raw("pre-27");
    let record = store.get_workspace(&id).await.unwrap().unwrap();
    assert_eq!(
        record.lifecycle,
        querymt_agent_core::worktree::domain::WorkspaceLifecycle::Provisioning
    );
    assert!(record.baseline.is_none(), "no fabricated baseline");
    assert_eq!(
        record.requested_baseline_mode,
        querymt_agent_core::worktree::domain::BaselineMode::CurrentWorkingTree
    );
    assert_eq!(record.requested_base_ref, None);
    assert_eq!(record.operation_id, "");
    assert_eq!(record.provisioning_phase, None);

    // The true first persisted intent round-trips once the replay inputs
    // are recorded.
    let mut intent = record.clone();
    intent.requested_base_ref = Some("refs/heads/main".into());
    intent.operation_id = "op-first".into();
    intent.provisioning_phase =
        Some(querymt_agent_core::worktree::domain::ProvisioningPhase::IntentPersisted);
    store.update_workspace(intent.clone()).await.unwrap();
    let loaded = store.get_workspace(&id).await.unwrap().unwrap();
    assert_eq!(loaded, intent);
}

#[tokio::test]
async fn task_lifecycle_is_atomic_revisioned_and_explicit() {
    use querymt_agent_core::session::domain::{TaskKind, TaskStatus};
    use querymt_agent_core::session::store::TaskPatch;

    let storage = SqliteStorage::connect(":memory:".into())
        .await
        .expect("in-memory storage");
    let session = storage
        .create_session(None, None, None, None)
        .await
        .expect("create session");

    let created = storage
        .create_and_bind_current_task(
            &session.public_id,
            TaskKind::Finite,
            "deliver the fix".to_string(),
            Some("tests pass".to_string()),
            "call-1",
        )
        .await
        .expect("create task");
    assert_eq!(created.revision, 1);
    assert_eq!(
        storage
            .get_current_task(&session.public_id)
            .await
            .expect("read current")
            .expect("current task")
            .public_id,
        created.public_id
    );

    let duplicate = storage
        .create_and_bind_current_task(
            &session.public_id,
            TaskKind::Finite,
            "ignored duplicate".to_string(),
            None,
            "call-1",
        )
        .await
        .expect("idempotent create");
    assert_eq!(duplicate.public_id, created.public_id);

    let updated = storage
        .patch_task_for_session(
            &session.public_id,
            &created.public_id,
            1,
            TaskPatch {
                acceptance_criteria: Some("all relevant tests pass".to_string()),
                ..TaskPatch::default()
            },
            "clarify criteria",
        )
        .await
        .expect("update task");
    assert_eq!(updated.revision, 2);

    let unchanged = storage
        .patch_task_for_session(
            &session.public_id,
            &created.public_id,
            2,
            TaskPatch {
                expected_deliverable: updated.expected_deliverable.clone(),
                acceptance_criteria: updated.acceptance_criteria.clone(),
                status: Some(updated.status),
                ..TaskPatch::default()
            },
            "repeat current state",
        )
        .await
        .expect("no-op update");
    assert_eq!(unchanged.revision, 2);
    assert_eq!(unchanged.updated_at, updated.updated_at);

    assert!(
        storage
            .patch_task_for_session(
                &session.public_id,
                &created.public_id,
                1,
                TaskPatch::default(),
                "stale update",
            )
            .await
            .is_err()
    );

    let completed = storage
        .complete_task_for_session(
            &session.public_id,
            &created.public_id,
            2,
            "cargo test passed",
        )
        .await
        .expect("complete task");
    assert_eq!(completed.status, TaskStatus::Done);
    assert_eq!(
        completed.completion_evidence.as_deref(),
        Some("cargo test passed")
    );
    assert!(completed.completed_at.is_some());
    assert!(
        storage
            .get_current_task(&session.public_id)
            .await
            .expect("read cleared current")
            .is_none()
    );
}

#[tokio::test]
async fn intent_projection_insert_and_binding_are_atomic() {
    use querymt_agent_core::session::domain::IntentSnapshot;
    use time::OffsetDateTime;

    let storage = SqliteStorage::connect(":memory:".into())
        .await
        .expect("in-memory storage");
    let session = storage
        .create_session(None, None, None, None)
        .await
        .expect("create session");
    let snapshot = IntentSnapshot {
        id: 0,
        session_id: session.id,
        task_id: None,
        summary: "implement the fix".to_string(),
        constraints: None,
        next_step_hint: None,
        revision: 1,
        source: "user_prompt".to_string(),
        source_ref: Some("message-1".to_string()),
        created_at: OffsetDateTime::now_utc(),
    };

    let stored = storage
        .create_and_set_current_intent_snapshot(&session.public_id, snapshot)
        .await
        .expect("persist intent projection");
    assert!(stored.id > 0);
    assert_eq!(
        storage
            .get_session(&session.public_id)
            .await
            .expect("read session")
            .expect("session")
            .current_intent_snapshot_id,
        Some(stored.id)
    );

    let missing = IntentSnapshot {
        id: 0,
        session_id: session.id,
        task_id: None,
        summary: "must roll back".to_string(),
        constraints: None,
        next_step_hint: None,
        revision: 2,
        source: "user_prompt".to_string(),
        source_ref: Some("message-2".to_string()),
        created_at: OffsetDateTime::now_utc(),
    };
    assert!(
        storage
            .create_and_set_current_intent_snapshot("missing-session", missing)
            .await
            .is_err()
    );
    assert_eq!(
        storage
            .list_intent_snapshots(&session.public_id)
            .await
            .expect("list snapshots")
            .len(),
        1
    );
}

#[tokio::test]
async fn intent_projection_rolls_back_when_fts_refresh_fails() {
    use querymt_agent_core::session::domain::IntentSnapshot;
    use time::OffsetDateTime;

    let storage = SqliteStorage::connect(":memory:".into())
        .await
        .expect("in-memory storage");
    let session = storage
        .create_session(None, None, None, None)
        .await
        .expect("create session");
    storage
        .run_blocking(|conn| {
            conn.execute_batch("DROP TABLE sessions_fts;")?;
            Ok(())
        })
        .await
        .expect("remove FTS table");
    let snapshot = IntentSnapshot {
        id: 0,
        session_id: session.id,
        task_id: None,
        summary: "must roll back".to_string(),
        constraints: None,
        next_step_hint: None,
        revision: 1,
        source: "user_prompt".to_string(),
        source_ref: Some("message-1".to_string()),
        created_at: OffsetDateTime::now_utc(),
    };

    assert!(
        storage
            .create_and_set_current_intent_snapshot(&session.public_id, snapshot)
            .await
            .is_err()
    );
    assert_eq!(
        storage
            .list_intent_snapshots(&session.public_id)
            .await
            .expect("list snapshots")
            .len(),
        0
    );
    assert_eq!(
        storage
            .get_session(&session.public_id)
            .await
            .expect("read session")
            .expect("session")
            .current_intent_snapshot_id,
        None
    );
}

#[tokio::test]
async fn connect_with_options_without_migration_keeps_db_unmodified() {
    let tmp = tempfile::NamedTempFile::new().expect("temp db file");
    let path = tmp.path().to_path_buf();

    let _storage = SqliteStorage::connect_with_options(path.clone(), false)
        .await
        .expect("connect without migrations");

    let conn = Connection::open(path).expect("reopen db");
    let has_migration_table: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='schema_migrations'",
            [],
            |row| row.get(0),
        )
        .expect("check migration table existence");
    assert_eq!(has_migration_table, 0);
}

#[tokio::test]
async fn session_runtime_binding_round_trips_profile_and_delegate() {
    let storage = SqliteStorage::connect(":memory:".into())
        .await
        .expect("in-memory storage");

    storage
        .set_session_runtime_binding(
            "delegate-session",
            "quorum",
            Some("coder"),
            Some("profile-sha"),
            Some("lock-sha"),
            Some("{}"),
        )
        .await
        .expect("persist runtime binding");

    let binding = storage
        .get_session_runtime_binding("delegate-session")
        .await
        .expect("load runtime binding")
        .expect("runtime binding");
    assert_eq!(binding.profile_id, "quorum");
    assert_eq!(binding.agent_id.as_deref(), Some("coder"));
    assert_eq!(
        storage
            .get_profile_binding("delegate-session")
            .await
            .expect("load compatibility profile binding")
            .as_deref(),
        Some("quorum")
    );

    assert_eq!(binding.profile_fingerprint.as_deref(), Some("profile-sha"));
    assert_eq!(binding.provider_lock_digest.as_deref(), Some("lock-sha"));
    assert_eq!(binding.provider_locks_json.as_deref(), Some("{}"));
}

#[tokio::test]
async fn session_runtime_binding_transaction_rolls_back_on_failure() {
    let storage = SqliteStorage::connect(":memory:".into())
        .await
        .expect("in-memory storage");
    storage
        .set_session_runtime_binding(
            "session-1",
            "old-profile",
            None,
            Some("old-fingerprint"),
            Some("old-lock"),
            Some("{}"),
        )
        .await
        .expect("seed binding");
    storage
        .run_blocking(|conn| {
            conn.execute_batch(
                "CREATE TRIGGER reject_provider_lock_update
                 BEFORE UPDATE ON profile_bindings
                 WHEN NEW.provider_locks_json = 'reject'
                 BEGIN
                    SELECT RAISE(ABORT, 'rejected provider lock');
                 END;",
            )
        })
        .await
        .expect("install failure trigger");

    storage
        .set_session_runtime_binding(
            "session-1",
            "new-profile",
            Some("coder"),
            Some("new-fingerprint"),
            Some("new-lock"),
            Some("reject"),
        )
        .await
        .expect_err("transaction must fail");

    let binding = storage
        .get_session_runtime_binding("session-1")
        .await
        .expect("load binding")
        .expect("original binding remains");
    assert_eq!(binding.profile_id, "old-profile");
    assert_eq!(binding.agent_id, None);
    assert_eq!(
        binding.profile_fingerprint.as_deref(),
        Some("old-fingerprint")
    );
    assert_eq!(binding.provider_lock_digest.as_deref(), Some("old-lock"));
    assert_eq!(binding.provider_locks_json.as_deref(), Some("{}"));
}

#[tokio::test]
async fn custom_model_crud_round_trip() {
    use querymt_agent_core::session::store::CustomModel;

    let storage = SqliteStorage::connect(":memory:".into())
        .await
        .expect("in-memory storage");

    let base = CustomModel {
        provider: "llama_cpp".to_string(),
        model_id: "hf:foo/bar:model.gguf".to_string(),
        display_name: "Model A".to_string(),
        config_json: serde_json::json!({"model": "hf:foo/bar:model.gguf"}),
        source_type: "hf".to_string(),
        source_ref: Some("foo/bar:model.gguf".to_string()),
        family: Some("Foo-Model".to_string()),
        quant: Some("Q8_0".to_string()),
        created_at: None,
        updated_at: None,
    };

    storage
        .upsert_custom_model(&base)
        .await
        .expect("insert custom model");

    let fetched = storage
        .get_custom_model("llama_cpp", "hf:foo/bar:model.gguf")
        .await
        .expect("get custom model")
        .expect("custom model exists");
    assert_eq!(fetched.display_name, "Model A");
    assert_eq!(fetched.source_type, "hf");

    let mut updated = fetched.clone();
    updated.display_name = "Model A Updated".to_string();
    storage
        .upsert_custom_model(&updated)
        .await
        .expect("update custom model");

    let listed = storage
        .list_custom_models("llama_cpp")
        .await
        .expect("list custom models");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].display_name, "Model A Updated");

    storage
        .delete_custom_model("llama_cpp", "hf:foo/bar:model.gguf")
        .await
        .expect("delete custom model");

    let after_delete = storage
        .get_custom_model("llama_cpp", "hf:foo/bar:model.gguf")
        .await
        .expect("get custom model after delete");
    assert!(after_delete.is_none());
}

// ══════════════════════════════════════════════════════════════════════
// EventJournal tests
// ══════════════════════════════════════════════════════════════════════

fn new_durable(session_id: &str, kind: AgentEventKind) -> NewDurableEvent {
    NewDurableEvent {
        session_seq: None,
        session_id: session_id.to_string(),
        origin: EventOrigin::Local,
        source_node: None,
        source_node_id: None,
        source_seq: None,
        kind,
    }
}

// ── Remote source identity (plan §15/§16) ─────────────────────────────────

#[tokio::test]
async fn remote_sync_checkpoint_survives_restart_and_live_events_cannot_advance_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sync.db");
    {
        let storage = SqliteStorage::connect(path.clone()).await.unwrap();
        storage
            .advance_remote_sync_cursor("s1", "node-a", 10, false)
            .await
            .unwrap();
        let mut live = new_durable("s1", AgentEventKind::Cancelled);
        live.origin = EventOrigin::Remote;
        live.source_node_id = Some("node-a".into());
        live.source_seq = Some(21);
        storage.append_durable_from_source(&live).await.unwrap();
        assert_eq!(
            storage.latest_source_seq("s1", "node-a").await.unwrap(),
            Some(21)
        );
    }
    let storage = SqliteStorage::connect(path).await.unwrap();
    assert_eq!(
        storage.remote_sync_cursor("s1", "node-a").await.unwrap(),
        Some(10)
    );
    assert_eq!(
        storage.remote_sync_cursor("s1", "node-b").await.unwrap(),
        None
    );
    storage
        .advance_remote_sync_cursor("s1", "node-a", 5, false)
        .await
        .unwrap();
    assert_eq!(
        storage.remote_sync_cursor("s1", "node-a").await.unwrap(),
        Some(10)
    );
}

#[tokio::test]
async fn remote_snapshot_orders_host_events_and_preserves_legacy_storage() {
    let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
    storage
        .append_durable(&new_durable("s1", AgentEventKind::SessionCreated))
        .await
        .unwrap();
    for (seq, kind) in [
        (3, AgentEventKind::Cancelled),
        (1, AgentEventKind::SessionCreated),
    ] {
        let mut event = new_durable("s1", kind);
        event.origin = EventOrigin::Remote;
        event.source_node_id = Some("node-a".into());
        event.source_seq = Some(seq);
        storage.append_durable_from_source(&event).await.unwrap();
    }
    assert_eq!(
        storage
            .load_remote_session_stream("s1", "node-a")
            .await
            .unwrap()
            .len(),
        3
    );
    storage
        .advance_remote_sync_cursor("s1", "node-a", 3, true)
        .await
        .unwrap();
    let snapshot = storage
        .load_remote_session_stream("s1", "node-a")
        .await
        .unwrap();
    assert_eq!(snapshot.len(), 2);
    assert!(matches!(snapshot[0].kind, AgentEventKind::SessionCreated));
    assert!(matches!(snapshot[1].kind, AgentEventKind::Cancelled));
    assert!(
        snapshot[0].stream_seq > snapshot[1].stream_seq,
        "retain local sequence identity, not source sequence"
    );
    assert_eq!(
        storage
            .load_session_stream("s1", None, None)
            .await
            .unwrap()
            .len(),
        3,
        "legacy rows are not deleted"
    );
}

#[tokio::test]
async fn journal_remote_source_insert_is_idempotent() {
    let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
    let journal: &dyn EventJournal = &storage;

    let mut event = new_durable("s1", AgentEventKind::SessionCreated);
    event.origin = EventOrigin::Remote;
    event.source_node = Some("peer-a".to_string());
    event.source_node_id = Some("node-a".to_string());
    event.source_seq = Some(7);

    let first = journal
        .append_durable_from_source(&event)
        .await
        .unwrap()
        .expect("first insert persists and returns the event");
    assert_eq!(first.stream_seq, 1);
    assert!(matches!(first.origin, EventOrigin::Remote));

    // Duplicate replay (same session/node/source_seq) is a no-op: no second
    // row and no stream_seq allocation (plan §15 "duplicate replay becomes a
    // no-op").
    let duplicate = journal.append_durable_from_source(&event).await.unwrap();
    assert!(
        duplicate.is_none(),
        "duplicate source identity must be ignored"
    );
    assert_eq!(journal.max_stream_seq("s1").await.unwrap(), 1);

    let stream = journal.load_session_stream("s1", None, None).await.unwrap();
    assert_eq!(stream.len(), 1);
    assert_eq!(stream[0].source_node.as_deref(), Some("peer-a"));

    // A different source sequence is a different event.
    let mut next = event.clone();
    next.kind = AgentEventKind::Cancelled;
    next.source_seq = Some(8);
    assert!(
        journal
            .append_durable_from_source(&next)
            .await
            .unwrap()
            .is_some()
    );
    assert_eq!(journal.max_stream_seq("s1").await.unwrap(), 2);
}

#[tokio::test]
async fn journal_source_cursor_is_per_session_and_node() {
    let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
    let journal: &dyn EventJournal = &storage;

    for (session, node, seq) in [
        ("s1", "node-a", 5),
        ("s1", "node-b", 3),
        ("s2", "node-a", 9),
    ] {
        let mut event = new_durable(session, AgentEventKind::SessionCreated);
        event.source_node_id = Some(node.to_string());
        event.source_seq = Some(seq);
        journal
            .append_durable_from_source(&event)
            .await
            .unwrap()
            .expect("identity insert persists");
    }

    // Cursors are scoped to (session_id, source_node_id).
    assert_eq!(
        journal.latest_source_seq("s1", "node-a").await.unwrap(),
        Some(5)
    );
    assert_eq!(
        journal.latest_source_seq("s1", "node-b").await.unwrap(),
        Some(3)
    );
    assert_eq!(
        journal.latest_source_seq("s2", "node-a").await.unwrap(),
        Some(9)
    );
    assert_eq!(
        journal.latest_source_seq("s2", "node-b").await.unwrap(),
        None
    );
    assert_eq!(
        journal.latest_source_seq("s3", "node-a").await.unwrap(),
        None
    );

    // The maximum source_seq wins over insertion order.
    let mut event = new_durable("s1", AgentEventKind::Cancelled);
    event.source_node_id = Some("node-a".to_string());
    event.source_seq = Some(11);
    journal
        .append_durable_from_source(&event)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        journal.latest_source_seq("s1", "node-a").await.unwrap(),
        Some(11)
    );

    // Stream tips reflect global stream_seq allocation (s1 owns rows 1, 2
    // and 4; s2 owns row 3).
    assert_eq!(journal.max_stream_seq("s1").await.unwrap(), 4);
    assert_eq!(journal.max_stream_seq("s2").await.unwrap(), 3);
    assert_eq!(journal.max_stream_seq("s4").await.unwrap(), 0);
}

#[tokio::test]
async fn journal_legacy_rows_without_source_cursor_remain_readable() {
    let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
    let journal: &dyn EventJournal = &storage;

    // Legacy/pre-migration shape: no source identity at all.
    journal
        .append_durable(&new_durable("s1", AgentEventKind::SessionCreated))
        .await
        .unwrap();

    // The identity-bearing API refuses identity-less events rather than
    // silently persisting undeduplicatable rows.
    assert!(
        journal
            .append_durable_from_source(&new_durable("s1", AgentEventKind::Cancelled))
            .await
            .is_err(),
        "append_durable_from_source requires source identity"
    );

    // No cursor can be derived from legacy rows: callers must treat the next
    // attachment as a new synchronization boundary (plan §16), never guess.
    assert_eq!(
        journal.latest_source_seq("s1", "node-a").await.unwrap(),
        None
    );

    // Legacy rows remain fully readable in the session stream.
    let stream = journal.load_session_stream("s1", None, None).await.unwrap();
    assert_eq!(stream.len(), 1);
    assert!(matches!(stream[0].origin, EventOrigin::Local));
    assert_eq!(stream[0].source_node, None);
}

/// Journal that only forwards `load_session_stream`, so
/// `last_unfinished_run` exercises the trait's default implementation.
struct StreamOnlyJournal(SqliteStorage);

#[async_trait::async_trait]
impl EventJournal for StreamOnlyJournal {
    async fn append_durable(&self, event: &NewDurableEvent) -> SessionResult<DurableEvent> {
        self.0.append_durable(event).await
    }
    async fn load_session_stream(
        &self,
        session_id: &str,
        after_seq: Option<i64>,
        limit: Option<usize>,
    ) -> SessionResult<Vec<DurableEvent>> {
        self.0
            .load_session_stream(session_id, after_seq, limit)
            .await
    }
    async fn load_global_stream(
        &self,
        after_seq: Option<i64>,
        limit: Option<usize>,
    ) -> SessionResult<Vec<DurableEvent>> {
        self.0.load_global_stream(after_seq, limit).await
    }
    async fn delete_session_events_range(
        &self,
        session_id: &str,
        from_seq: i64,
        before_seq: Option<i64>,
    ) -> SessionResult<usize> {
        self.0
            .delete_session_events_range(session_id, from_seq, before_seq)
            .await
    }
    async fn append_durable_from_source(
        &self,
        event: &NewDurableEvent,
    ) -> SessionResult<Option<DurableEvent>> {
        self.0.append_durable_from_source(event).await
    }
    async fn latest_source_seq(&self, s: &str, n: &str) -> SessionResult<Option<i64>> {
        self.0.latest_source_seq(s, n).await
    }
    async fn remote_sync_cursor(&self, s: &str, n: &str) -> SessionResult<Option<i64>> {
        self.0.remote_sync_cursor(s, n).await
    }
    async fn advance_remote_sync_cursor(
        &self,
        s: &str,
        n: &str,
        seq: i64,
        complete: bool,
    ) -> SessionResult<()> {
        self.0.advance_remote_sync_cursor(s, n, seq, complete).await
    }
    async fn load_remote_session_stream(
        &self,
        s: &str,
        n: &str,
    ) -> SessionResult<Vec<DurableEvent>> {
        self.0.load_remote_session_stream(s, n).await
    }
    async fn max_stream_seq(&self, session_id: &str) -> SessionResult<i64> {
        self.0.max_stream_seq(session_id).await
    }
}

/// Walk the whole history in pages of `page` events in both directions and
/// assert that every position is seen exactly once, in ascending order.
async fn assert_paging_visits_each_event_once(
    journal: &dyn EventJournal,
    session: &str,
    node: Option<&str>,
    expected: &[i64],
    page: usize,
) {
    let mut forward = Vec::new();
    let mut after = 0;
    loop {
        let chunk = journal
            .load_history_page(session, node, HistoryPageDirection::Forward { after }, page)
            .await
            .unwrap();
        if chunk.is_empty() {
            break;
        }
        assert!(chunk.len() <= page);
        let positions: Vec<i64> = chunk.iter().map(|(p, _)| *p).collect();
        assert!(positions.windows(2).all(|w| w[0] < w[1]), "{positions:?}");
        after = *positions.last().unwrap();
        forward.extend(positions);
    }
    assert_eq!(forward, expected, "forward paging");

    let mut backward: Vec<i64> = Vec::new();
    let mut before = None;
    loop {
        let chunk = journal
            .load_history_page(
                session,
                node,
                HistoryPageDirection::Backward { before },
                page,
            )
            .await
            .unwrap();
        if chunk.is_empty() {
            break;
        }
        assert!(chunk.len() <= page);
        let positions: Vec<i64> = chunk.iter().map(|(p, _)| *p).collect();
        assert!(positions.windows(2).all(|w| w[0] < w[1]), "{positions:?}");
        before = Some(positions[0]);
        backward.splice(0..0, positions);
    }
    assert_eq!(backward, expected, "backward paging");
}

async fn seed_local_history(journal: &dyn EventJournal, session: &str, count: usize) {
    for _ in 0..count {
        journal
            .append_durable(&new_durable(session, AgentEventKind::Cancelled))
            .await
            .unwrap();
    }
}

async fn seed_remote_history(journal: &dyn EventJournal, session: &str, seqs: &[i64]) {
    for &source_seq in seqs {
        journal
            .append_durable_from_source(&NewDurableEvent {
                origin: EventOrigin::Remote,
                source_node: Some("peer".to_string()),
                source_node_id: Some("node-a".to_string()),
                source_seq: Some(source_seq),
                ..new_durable(session, AgentEventKind::Cancelled)
            })
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn history_paging_local_returns_each_event_once_in_both_directions() {
    let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
    let journal: &dyn EventJournal = &storage;
    seed_local_history(journal, "other", 3).await;
    seed_local_history(journal, "s1", 7).await;
    let all: Vec<i64> = journal
        .load_session_page("s1", None, None)
        .await
        .unwrap()
        .iter()
        .map(|e| e.stream_seq)
        .collect();
    for page in [1, 3, 7, 50] {
        assert_paging_visits_each_event_once(journal, "s1", None, &all, page).await;
    }
    assert!(
        journal
            .load_history_page(
                "s1",
                None,
                HistoryPageDirection::Backward { before: None },
                0
            )
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn history_paging_default_impl_matches_override() {
    let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
    seed_local_history(&storage, "s1", 7).await;
    seed_remote_history(&storage, "r1", &[1, 2, 3, 4, 5, 6]).await;
    storage
        .add_remote_coverage("r1", "node-a", 1, 6)
        .await
        .unwrap();
    let all: Vec<i64> = storage
        .load_session_page("s1", None, None)
        .await
        .unwrap()
        .iter()
        .map(|e| e.stream_seq)
        .collect();
    // Backends that don't override `load_remote_history` report `stream_seq`
    // as the position of remote rows (trait default).
    let remote_default_positions: Vec<i64> = storage
        .load_remote_session_stream("r1", "node-a")
        .await
        .unwrap()
        .iter()
        .map(|e| e.stream_seq)
        .collect();
    let default_impl = StreamOnlyJournal(storage);
    for page in [1, 2, 4, 20] {
        assert_paging_visits_each_event_once(&default_impl, "s1", None, &all, page).await;
        assert_paging_visits_each_event_once(
            &default_impl,
            "r1",
            Some("node-a"),
            &remote_default_positions,
            page,
        )
        .await;
    }
}

#[tokio::test]
async fn history_paging_remote_uses_source_positions_and_covered_ranges_only() {
    let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
    let journal: &dyn EventJournal = &storage;
    // Tail-first arrival order, one stray uncovered event (5), and an older
    // covered range separated by a gap.
    seed_remote_history(journal, "r1", &[20, 21, 22, 23, 5, 10, 11, 12, 1, 2, 3]).await;
    journal
        .add_remote_coverage("r1", "node-a", 20, 23)
        .await
        .unwrap();
    journal
        .add_remote_coverage("r1", "node-a", 10, 12)
        .await
        .unwrap();
    journal
        .add_remote_coverage("r1", "node-a", 1, 3)
        .await
        .unwrap();
    let expected = [1, 2, 3, 10, 11, 12, 20, 21, 22, 23];
    for page in [1, 2, 3, 4, 10, 100] {
        assert_paging_visits_each_event_once(journal, "r1", Some("node-a"), &expected, page).await;
    }
    // The page read agrees with the whole-history read.
    let whole: Vec<i64> = journal
        .load_remote_history("r1", "node-a")
        .await
        .unwrap()
        .into_iter()
        .map(|(p, _)| p)
        .collect();
    assert_eq!(whole, expected);
    // Exclusive bounds at range edges.
    let page = journal
        .load_history_page(
            "r1",
            Some("node-a"),
            HistoryPageDirection::Backward { before: Some(20) },
            2,
        )
        .await
        .unwrap();
    assert_eq!(
        page.iter().map(|(p, _)| *p).collect::<Vec<_>>(),
        vec![11, 12]
    );
    let page = journal
        .load_history_page(
            "r1",
            Some("node-a"),
            HistoryPageDirection::Forward { after: 3 },
            2,
        )
        .await
        .unwrap();
    assert_eq!(
        page.iter().map(|(p, _)| *p).collect::<Vec<_>>(),
        vec![10, 11]
    );
}

async fn assert_last_unfinished_run_semantics(journal: &dyn EventJournal) {
    let started = |id: &str| AgentEventKind::RunStarted {
        run_id: id.to_string(),
        origin: "interactive".to_string(),
    };
    let completed = |id: &str| AgentEventKind::RunCompleted {
        run_id: id.to_string(),
        outcome: "completed".to_string(),
        stop_type: None,
        reason: None,
    };
    let append = |session: &'static str, kind: AgentEventKind| async move {
        journal
            .append_durable(&new_durable(session, kind))
            .await
            .unwrap();
    };

    // No runs.
    append("none", AgentEventKind::SessionCreated).await;
    assert_eq!(journal.last_unfinished_run("none").await.unwrap(), None);

    // Matched run.
    append("matched", started("a")).await;
    append("matched", completed("a")).await;
    assert_eq!(journal.last_unfinished_run("matched").await.unwrap(), None);

    // Unmatched last run, after a matched one.
    append("last", started("a")).await;
    append("last", completed("a")).await;
    append("last", started("b")).await;
    assert_eq!(
        journal
            .last_unfinished_run("last")
            .await
            .unwrap()
            .as_deref(),
        Some("b")
    );

    // Unmatched earlier run followed by a matched later run: the earlier one
    // is still the last unfinished run.
    append("earlier", started("a")).await;
    append("earlier", started("b")).await;
    append("earlier", completed("b")).await;
    assert_eq!(
        journal
            .last_unfinished_run("earlier")
            .await
            .unwrap()
            .as_deref(),
        Some("a")
    );

    // Other sessions are never consulted.
    assert_eq!(journal.last_unfinished_run("unknown").await.unwrap(), None);

    // Events mirrored from a remote host describe runs that host owns and
    // closes; they are never orphans of this node.
    let remote_started = NewDurableEvent {
        origin: EventOrigin::Remote,
        source_node: Some("peer".to_string()),
        source_node_id: Some("node-a".to_string()),
        source_seq: Some(1),
        ..new_durable("mirrored", started("remote-run"))
    };
    journal
        .append_durable_from_source(&remote_started)
        .await
        .unwrap();
    assert_eq!(journal.last_unfinished_run("mirrored").await.unwrap(), None);
    // A local unfinished run in the same session is still found.
    append("mirrored", started("local-run")).await;
    assert_eq!(
        journal
            .last_unfinished_run("mirrored")
            .await
            .unwrap()
            .as_deref(),
        Some("local-run")
    );
}

#[tokio::test]
async fn last_unfinished_run_query_uses_run_lifecycle_index() {
    let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
    let conn = storage.conn_for_test();
    let conn = conn.lock();
    // Plan the production query itself, against the migrated schema, so a
    // drift on either side (query or index predicate) fails here.
    let plan: Vec<String> = conn
        .prepare(&format!("EXPLAIN QUERY PLAN {LAST_UNFINISHED_RUN_SQL}"))
        .unwrap()
        .query_map(["s"], |row| row.get::<_, String>(3))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert!(
        plan.iter()
            .any(|step| step.contains("idx_event_journal_run_lifecycle")),
        "query must use the partial index, plan: {plan:?}"
    );
    // The SQL literals must stay in sync with the lifecycle tags it decodes.
    for tag in [
        AgentEventKind::RUN_STARTED_TAG,
        AgentEventKind::RUN_COMPLETED_TAG,
    ] {
        assert!(
            LAST_UNFINISHED_RUN_SQL.contains(&format!("'{tag}'")),
            "lifecycle query is missing the {tag:?} literal"
        );
    }
}

#[tokio::test]
async fn journal_last_unfinished_run_sqlite_override() {
    let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
    assert_last_unfinished_run_semantics(&storage).await;
}

#[tokio::test]
async fn journal_last_unfinished_run_default_impl() {
    let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
    assert_last_unfinished_run_semantics(&StreamOnlyJournal(storage)).await;
}

async fn assert_last_provider_changed_semantics(journal: &dyn EventJournal) {
    let selection = |model: &str| AgentEventKind::ProviderChanged {
        provider: "p".into(),
        model: model.into(),
        config_id: 1,
        context_limit: None,
        provider_node_id: None,
        model_id: None,
        compact_at: None,
    };
    assert!(journal.last_provider_changed("s1").await.unwrap().is_none());

    journal
        .append_durable(&new_durable("s1", selection("first")))
        .await
        .unwrap();
    journal
        .append_durable(&new_durable("s2", selection("other-session")))
        .await
        .unwrap();
    journal
        .append_durable(&new_durable("s1", selection("second")))
        .await
        .unwrap();
    journal
        .append_durable(&new_durable("s1", AgentEventKind::Cancelled))
        .await
        .unwrap();

    let last = journal.last_provider_changed("s1").await.unwrap().unwrap();
    assert!(
        matches!(&last.kind, AgentEventKind::ProviderChanged { model, .. } if model == "second"),
        "{:?}",
        last.kind
    );
    assert!(
        journal
            .last_provider_changed("unknown")
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn journal_last_provider_changed_sqlite_override() {
    let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
    assert_last_provider_changed_semantics(&storage).await;
}

#[tokio::test]
async fn journal_last_provider_changed_default_impl() {
    let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
    assert_last_provider_changed_semantics(&StreamOnlyJournal(storage)).await;
}

#[tokio::test]
async fn journal_append_durable_assigns_monotonic_seq() {
    let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
    let journal: &dyn EventJournal = &storage;

    let e1 = journal
        .append_durable(&new_durable("s1", AgentEventKind::SessionCreated))
        .await
        .unwrap();
    let e2 = journal
        .append_durable(&new_durable("s1", AgentEventKind::Cancelled))
        .await
        .unwrap();

    assert!(
        e2.stream_seq > e1.stream_seq,
        "seq must be monotonically increasing"
    );
    assert_ne!(e1.event_id, e2.event_id, "event_ids must be unique");
}

#[tokio::test]
async fn journal_append_durable_returns_correct_fields() {
    let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
    let journal: &dyn EventJournal = &storage;

    let evt = journal
        .append_durable(&NewDurableEvent {
            session_seq: None,
            session_id: "sess-x".to_string(),
            origin: EventOrigin::Remote,
            source_node: Some("node-a".to_string()),
            source_node_id: None,
            source_seq: None,
            kind: AgentEventKind::Cancelled,
        })
        .await
        .unwrap();

    assert_eq!(evt.session_id, "sess-x");
    assert!(matches!(evt.origin, EventOrigin::Remote));
    assert_eq!(evt.source_node.as_deref(), Some("node-a"));
    assert!(matches!(evt.kind, AgentEventKind::Cancelled));
    assert!(evt.stream_seq >= 1);
    assert!(!evt.event_id.is_empty());
    assert!(evt.timestamp > 0);
}

#[tokio::test]
async fn journal_load_session_stream_returns_only_matching_session() {
    let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
    let journal: &dyn EventJournal = &storage;

    journal
        .append_durable(&new_durable("s1", AgentEventKind::SessionCreated))
        .await
        .unwrap();
    journal
        .append_durable(&new_durable("s2", AgentEventKind::SessionCreated))
        .await
        .unwrap();
    journal
        .append_durable(&new_durable("s1", AgentEventKind::Cancelled))
        .await
        .unwrap();

    let s1_events = journal.load_session_stream("s1", None, None).await.unwrap();
    assert_eq!(s1_events.len(), 2);
    assert!(s1_events.iter().all(|e| e.session_id == "s1"));

    let s2_events = journal.load_session_stream("s2", None, None).await.unwrap();
    assert_eq!(s2_events.len(), 1);
}

#[tokio::test]
async fn journal_load_session_stream_respects_after_seq_cursor() {
    let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
    let journal: &dyn EventJournal = &storage;

    let e1 = journal
        .append_durable(&new_durable("s1", AgentEventKind::SessionCreated))
        .await
        .unwrap();
    let _e2 = journal
        .append_durable(&new_durable("s1", AgentEventKind::Cancelled))
        .await
        .unwrap();
    let _e3 = journal
        .append_durable(&new_durable(
            "s1",
            AgentEventKind::Error {
                message: "x".into(),
            },
        ))
        .await
        .unwrap();

    let after_first = journal
        .load_session_stream("s1", Some(e1.stream_seq), None)
        .await
        .unwrap();
    assert_eq!(after_first.len(), 2);
    assert!(after_first[0].stream_seq > e1.stream_seq);
}

#[tokio::test]
async fn journal_load_session_stream_respects_limit() {
    let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
    let journal: &dyn EventJournal = &storage;

    for _ in 0..5 {
        journal
            .append_durable(&new_durable("s1", AgentEventKind::Cancelled))
            .await
            .unwrap();
    }

    let limited = journal
        .load_session_stream("s1", None, Some(2))
        .await
        .unwrap();
    assert_eq!(limited.len(), 2);
}

#[tokio::test]
async fn journal_full_history_is_not_capped_and_explicit_limits_remain_bounded() {
    let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
    let journal: &dyn EventJournal = &storage;
    for _ in 0..10_001 {
        journal
            .append_durable(&new_durable("s1", AgentEventKind::Cancelled))
            .await
            .unwrap();
    }
    let events = journal.load_session_stream("s1", None, None).await.unwrap();
    assert_eq!(events.len(), 10_001);
    assert!(
        events
            .windows(2)
            .all(|pair| pair[0].stream_seq < pair[1].stream_seq)
    );
    assert_eq!(
        journal.load_global_stream(None, None).await.unwrap().len(),
        10_001
    );
    for limit in [0, 2, 10_000, usize::MAX] {
        let expected = limit.min(10_001);
        assert_eq!(
            journal
                .load_session_stream("s1", None, Some(limit))
                .await
                .unwrap()
                .len(),
            expected
        );
        assert_eq!(
            journal
                .load_global_stream(None, Some(limit))
                .await
                .unwrap()
                .len(),
            expected
        );
    }
    assert_eq!(
        journal
            .load_session_stream("s1", Some(events[9_999].stream_seq), None)
            .await
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn journal_load_global_stream_returns_all_sessions() {
    let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
    let journal: &dyn EventJournal = &storage;

    journal
        .append_durable(&new_durable("s1", AgentEventKind::SessionCreated))
        .await
        .unwrap();
    journal
        .append_durable(&new_durable("s2", AgentEventKind::SessionCreated))
        .await
        .unwrap();

    let global = journal.load_global_stream(None, None).await.unwrap();
    assert_eq!(global.len(), 2);
}

#[tokio::test]
async fn journal_load_global_stream_respects_cursor() {
    let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
    let journal: &dyn EventJournal = &storage;

    let e1 = journal
        .append_durable(&new_durable("s1", AgentEventKind::SessionCreated))
        .await
        .unwrap();
    journal
        .append_durable(&new_durable("s2", AgentEventKind::SessionCreated))
        .await
        .unwrap();

    let after = journal
        .load_global_stream(Some(e1.stream_seq), None)
        .await
        .unwrap();
    assert_eq!(after.len(), 1);
    assert_eq!(after[0].session_id, "s2");
}

#[tokio::test]
async fn journal_durable_event_never_replayed_for_ephemeral_kind() {
    // Verify that classify_durability correctly identifies ephemeral events;
    // the EventSink will use this to route. The journal itself doesn't filter.
    assert_eq!(
        querymt_agent_core::events::classify_durability(&AgentEventKind::AssistantContentDelta {
            content: "x".into(),
            message_id: "m".into(),
        }),
        querymt_agent_core::events::Durability::Ephemeral
    );
}

#[tokio::test]
async fn journal_empty_session_returns_empty_vec() {
    let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
    let journal: &dyn EventJournal = &storage;

    let events = journal
        .load_session_stream("nonexistent", None, None)
        .await
        .unwrap();
    assert!(events.is_empty());
}

#[tokio::test]
async fn journal_ordering_is_monotonic_per_stream() {
    let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
    let journal: &dyn EventJournal = &storage;

    for _ in 0..10 {
        journal
            .append_durable(&new_durable("s1", AgentEventKind::Cancelled))
            .await
            .unwrap();
    }

    let events = journal.load_session_stream("s1", None, None).await.unwrap();
    for window in events.windows(2) {
        assert!(
            window[1].stream_seq > window[0].stream_seq,
            "stream_seq must be strictly increasing"
        );
    }
}

#[tokio::test]
async fn journal_replay_orders_by_producer_session_seq() {
    let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
    let journal: &dyn EventJournal = &storage;

    // Persisted in the opposite order from production (as racing writers did).
    for (seq, kind) in [
        (2, AgentEventKind::Cancelled),
        (1, AgentEventKind::SessionCreated),
    ] {
        let mut event = new_durable("s1", kind);
        event.session_seq = Some(seq);
        journal.append_durable(&event).await.unwrap();
    }

    let events = journal.load_session_stream("s1", None, None).await.unwrap();
    let seqs: Vec<i64> = events.iter().map(|e| e.session_seq).collect();
    assert_eq!(seqs, vec![1, 2], "replay follows production order");
    assert!(matches!(events[0].kind, AgentEventKind::SessionCreated));
    assert_eq!(journal.max_session_seq("s1").await.unwrap(), 2);
    assert_eq!(journal.max_session_seq("other").await.unwrap(), 0);
}

#[tokio::test]
async fn journal_rejects_duplicate_session_seq_but_allows_unsequenced_rows() {
    let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
    let journal: &dyn EventJournal = &storage;

    let mut sequenced = new_durable("s1", AgentEventKind::SessionCreated);
    sequenced.session_seq = Some(1);
    journal.append_durable(&sequenced).await.unwrap();
    assert!(
        journal.append_durable(&sequenced).await.is_err(),
        "(session_id, session_seq) is unique"
    );

    // Unsequenced rows (annotations) store NULL and never collide.
    for _ in 0..2 {
        let stored = journal
            .append_durable(&new_durable("s1", AgentEventKind::Cancelled))
            .await
            .unwrap();
        assert_eq!(stored.session_seq, 0);
    }
}

/// A session with one delegation in `status`.
async fn delegation_in(storage: &SqliteStorage, status: DelegationStatus) -> (String, Delegation) {
    let session = storage
        .create_session(None, None, None, None)
        .await
        .unwrap();
    let delegation = storage
        .create_delegation(Delegation {
            isolation: Default::default(),
            id: 0,
            public_id: String::new(),
            session_id: session.id,
            task_id: None,
            target_agent_id: "coder".into(),
            objective: "work".into(),
            objective_hash: querymt_agent_core::hash::RapidHash::new(b"work"),
            context: None,
            constraints: None,
            expected_output: None,
            verification_spec: None,
            planning_summary: None,
            status,
            retry_count: 0,
            created_at: time::OffsetDateTime::now_utc(),
            completed_at: None,
        })
        .await
        .unwrap();
    (session.public_id, delegation)
}

/// The status and the terminal event of a delegation are written together or
/// not at all.
#[tokio::test]
async fn delegation_end_writes_status_and_event_together() {
    let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
    let (session, delegation) = delegation_in(&storage, DelegationStatus::Running).await;
    let id = delegation.public_id.clone();
    let state = async || {
        let row = storage.get_delegation(&id).await.unwrap().unwrap();
        let events = storage
            .load_delegation_terminals(&session, std::slice::from_ref(&id))
            .await
            .unwrap();
        (row.status, row.completed_at.is_some(), events.len())
    };
    let completed = |seq| {
        let mut event = new_durable(
            &session,
            AgentEventKind::DelegationCompleted {
                delegation_id: id.clone(),
                result: Some("done".into()),
            },
        );
        event.session_seq = Some(seq);
        event
    };

    // The event cannot be written (its number is taken): no status either.
    let mut taken = new_durable(&session, AgentEventKind::SessionCreated);
    taken.session_seq = Some(1);
    storage.append_durable(&taken).await.unwrap();
    let running = [DelegationStatus::Running];
    assert!(
        storage
            .append_delegation_end(&completed(1), &running)
            .await
            .is_err()
    );
    assert_eq!(state().await, (DelegationStatus::Running, false, 0));

    // Not in an expected status: no event either.
    let requested = [DelegationStatus::Requested];
    let lost = storage
        .append_delegation_end(&completed(2), &requested)
        .await;
    assert!(lost.unwrap().is_none());
    assert_eq!(state().await, (DelegationStatus::Running, false, 0));

    let won = storage.append_delegation_end(&completed(2), &running).await;
    assert!(won.unwrap().is_some());
    let again = storage.append_delegation_end(&completed(3), &running).await;
    assert!(again.unwrap().is_none());
    assert_eq!(state().await, (DelegationStatus::Complete, true, 1));
}

/// `0048` reports the delegations that ended without their event, once, and
/// nothing else.
#[tokio::test]
async fn missing_delegation_ends_are_recorded_once() {
    let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
    let mut expected = Vec::new();
    for (status, requested, terminals) in [
        (DelegationStatus::Complete, true, 1),
        (DelegationStatus::Failed, true, 1),
        (DelegationStatus::Cancelled, true, 1),
        (DelegationStatus::Running, true, 0),
        // Its events were rewound.
        (DelegationStatus::Failed, false, 0),
    ] {
        let (session, delegation) = delegation_in(&storage, status).await;
        if requested {
            let kind = AgentEventKind::DelegationRequested {
                delegation: delegation.clone(),
                tool_call_id: None,
                batch_id: None,
                cycle_id: None,
                handoff_from: None,
            };
            storage
                .append_durable(&new_durable(&session, kind))
                .await
                .unwrap();
        }
        expected.push((session, delegation.public_id, status, terminals));
    }

    let migration = MIGRATIONS
        .iter()
        .find(|m| m.version == "0048_missing_delegation_ends")
        .unwrap();
    for _ in 0..2 {
        migration.apply_raw(&mut storage.conn().lock()).unwrap();
        for (session, id, status, terminals) in &expected {
            let events = storage
                .load_delegation_terminals(session, std::slice::from_ref(id))
                .await
                .unwrap();
            assert_eq!(events.len(), *terminals, "{status:?}");
            for event in events {
                assert_eq!(event.kind.delegation_end(), Some((id.as_str(), *status)));
            }
        }
    }
}

#[tokio::test]
async fn journal_batch_append_keeps_order_and_isolates_failures() {
    let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
    let journal: &dyn EventJournal = &storage;

    let batch: Vec<NewDurableEvent> = (1..=3)
        .map(|seq| {
            let mut event = new_durable("s1", AgentEventKind::Cancelled);
            event.session_seq = Some(seq);
            event
        })
        .collect();
    let results = journal.append_durable_batch(&batch).await;
    let stored: Vec<i64> = results
        .iter()
        .map(|r| r.as_ref().unwrap().session_seq)
        .collect();
    assert_eq!(stored, vec![1, 2, 3]);

    // One colliding event fails alone; its neighbours still persist.
    let mut next = batch.clone();
    next[1].session_seq = Some(2); // duplicate of the stored row
    next[0].session_seq = Some(4);
    next[2].session_seq = Some(5);
    let results = journal.append_durable_batch(&next).await;
    assert!(results[0].is_ok() && results[1].is_err() && results[2].is_ok());
    assert_eq!(journal.max_session_seq("s1").await.unwrap(), 5);
}

/// A batch blocked by another writer waits one busy timeout for its start and
/// one for all its single-event fallbacks together, not one per event; the
/// events it could not write are answered with a transient busy error.
#[tokio::test]
async fn blocked_journal_batch_bounds_its_lock_wait() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sessions.db");
    let storage = SqliteStorage::connect(path.clone()).await.unwrap();
    let timeout = std::time::Duration::from_millis(100);
    storage
        .conn_for_test()
        .lock()
        .busy_timeout(timeout)
        .unwrap();
    let blocker = rusqlite::Connection::open(&path).unwrap();
    blocker.execute_batch("BEGIN IMMEDIATE;").unwrap();

    let journal: &dyn EventJournal = &storage;
    let batch: Vec<NewDurableEvent> = (1..=20)
        .map(|seq| {
            let mut event = new_durable("s1", AgentEventKind::Cancelled);
            event.session_seq = Some(seq);
            event
        })
        .collect();
    let started = std::time::Instant::now();
    let results = journal.append_durable_batch(&batch).await;
    let elapsed = started.elapsed();
    // Two timeouts (0.2 s) expected; per-event waits would take 21 (2.1 s).
    // The bound leaves room for scheduling stalls on loaded CI runners and
    // stays below the per-event regression.
    assert!(elapsed < timeout * 15, "waited {elapsed:?}");
    assert_eq!(results.len(), 20);
    for result in &results {
        let err = result.as_ref().unwrap_err();
        assert!(err.is_transient(), "busy, not a hard failure: {err}");
    }

    blocker.execute_batch("ROLLBACK;").unwrap();
    // The connection's own busy timeout is restored.
    let restored: i64 = storage
        .conn_for_test()
        .lock()
        .pragma_query_value(None, "busy_timeout", |row| row.get(0))
        .unwrap();
    assert_eq!(restored, 100);
    // Unblocked, the same batch persists every event at its requested number.
    let stored: Vec<i64> = journal
        .append_durable_batch(&batch)
        .await
        .into_iter()
        .map(|result| result.unwrap().session_seq)
        .collect();
    assert_eq!(stored, (1..=20).collect::<Vec<i64>>());
}

/// A read-only open reads the content store and refuses writes.
#[tokio::test]
async fn read_only_storage_reads_the_content_store_and_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sessions.db");
    let storage = SqliteStorage::connect_without_maintenance_task(path.clone())
        .await
        .unwrap();
    let session = storage
        .create_session(None, None, None, None)
        .await
        .unwrap();
    drop(storage);

    let read_only = SqliteStorage::open_read_only(path).await.unwrap();
    read_only.content_store_stats().await.unwrap();
    assert!(read_only.verify_content_store().await.unwrap().is_empty());
    assert!(
        read_only
            .get_session(&session.public_id)
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        read_only
            .create_session(None, None, None, None)
            .await
            .is_err(),
        "a read-only storage writes nothing"
    );
}

#[tokio::test]
async fn journal_relayed_events_keep_host_session_seq_and_dedup() {
    let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
    let journal: &dyn EventJournal = &storage;

    let mut event = new_durable("s1", AgentEventKind::SessionCreated);
    event.origin = EventOrigin::Remote;
    event.source_node_id = Some("node-a".to_string());
    event.source_seq = Some(40);
    event.session_seq = Some(7);

    let stored = journal
        .append_durable_from_source(&event)
        .await
        .unwrap()
        .expect("first relay persists");
    assert_eq!(stored.session_seq, 7, "host sequence is kept as-is");
    assert!(
        journal
            .append_durable_from_source(&event)
            .await
            .unwrap()
            .is_none(),
        "replayed relay is a no-op"
    );

    let replay = journal.load_session_stream("s1", None, None).await.unwrap();
    assert_eq!(replay.len(), 1);
    assert_eq!(replay[0].session_seq, 7);
}

/// The host's numbering is a separate sequence: a relayed row may carry the
/// same `session_seq` as a local row without being rejected, and the local
/// counter ignores relayed numbers.
#[tokio::test]
async fn journal_relayed_session_seq_does_not_collide_with_local_numbering() {
    let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
    let journal: &dyn EventJournal = &storage;

    let mut local = new_durable("s1", AgentEventKind::SessionCreated);
    local.session_seq = Some(1);
    journal.append_durable(&local).await.unwrap();

    let mut relayed = new_durable("s1", AgentEventKind::Cancelled);
    relayed.origin = EventOrigin::Remote;
    relayed.source_node_id = Some("node-a".to_string());
    relayed.source_seq = Some(90);
    relayed.session_seq = Some(1);
    assert!(
        journal
            .append_durable_from_source(&relayed)
            .await
            .unwrap()
            .is_some(),
        "relayed row with the same number as a local row is stored"
    );

    let mut high = relayed.clone();
    high.source_seq = Some(91);
    high.session_seq = Some(500);
    journal.append_durable_from_source(&high).await.unwrap();
    assert_eq!(
        journal.max_session_seq("s1").await.unwrap(),
        1,
        "local counter ignores relayed numbers"
    );

    // Local numbers stay unique.
    assert!(journal.append_durable(&local).await.is_err());
}

/// Pages served to other nodes are strictly increasing in `stream_seq` even
/// when the rows were stored out of production order.
#[tokio::test]
async fn journal_page_is_raw_stream_seq_order_while_replay_restores_production_order() {
    let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
    let journal: &dyn EventJournal = &storage;

    for seq in [3, 1, 2] {
        let mut event = new_durable("s1", AgentEventKind::Cancelled);
        event.session_seq = Some(seq);
        journal.append_durable(&event).await.unwrap();
    }

    let page = journal.load_session_page("s1", None, None).await.unwrap();
    let stream: Vec<i64> = page.iter().map(|e| e.stream_seq).collect();
    assert!(stream.windows(2).all(|w| w[0] < w[1]), "{stream:?}");
    let session: Vec<i64> = page.iter().map(|e| e.session_seq).collect();
    assert_eq!(session, vec![3, 1, 2], "raw insert order");

    let replay = journal.load_session_stream("s1", None, None).await.unwrap();
    let session: Vec<i64> = replay.iter().map(|e| e.session_seq).collect();
    assert_eq!(session, vec![1, 2, 3], "replay follows production order");

    let tail = journal
        .load_session_page("s1", Some(page[0].stream_seq), Some(1))
        .await
        .unwrap();
    assert_eq!(tail.len(), 1);
    assert_eq!(tail[0].stream_seq, page[1].stream_seq);
}

/// Unsequenced rows keep their insert slot instead of jumping to the front.
#[tokio::test]
async fn journal_replay_keeps_unsequenced_rows_in_their_slot() {
    let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
    let journal: &dyn EventJournal = &storage;

    let mut a = new_durable("s1", AgentEventKind::SessionCreated);
    a.session_seq = Some(2);
    journal.append_durable(&a).await.unwrap();
    journal
        .append_durable(&new_durable("s1", AgentEventKind::Cancelled))
        .await
        .unwrap();
    let mut b = new_durable("s1", AgentEventKind::SessionCreated);
    b.session_seq = Some(1);
    journal.append_durable(&b).await.unwrap();

    let replay = journal.load_session_stream("s1", None, None).await.unwrap();
    let session: Vec<i64> = replay.iter().map(|e| e.session_seq).collect();
    assert_eq!(session, vec![1, 0, 2]);
}

#[test]
fn migration_0024_backfills_local_rows_from_stream_order_and_leaves_relayed_null() {
    let mut conn = Connection::open_in_memory().unwrap();
    conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
    // Only the steps before the journal rebuild: the raw SQL below writes the
    // old journal shape.
    for migration in MIGRATIONS
        .iter()
        .take_while(|m| m.version != "0043_remove_deleted_session_leftovers")
        .filter(|m| m.version != "0024_event_journal_session_seq")
    {
        migration.apply_raw(&mut conn).unwrap();
    }

    let insert = |id: &str, stream_seq: i64, session: &str, origin: &str, node_id: Option<&str>| {
        conn.execute(
            "INSERT INTO event_journal \
             (event_id, stream_seq, session_id, timestamp, origin, source_node, source_node_id, source_seq, kind, payload_json) \
             VALUES (?1, ?2, ?3, 1, ?4, NULL, ?5, ?6, 'cancelled', '{\"type\":\"cancelled\"}')",
            rusqlite::params![id, stream_seq, session, origin, node_id, node_id.map(|_| stream_seq)],
        )
        .unwrap();
    };
    insert("a1", 1, "s1", "local", None);
    insert("b1", 2, "s2", "local", None);
    insert("a2", 3, "s1", "local", None);
    insert("r1", 4, "s1", "remote", Some("node-a"));
    insert("a3", 5, "s1", "local", None);

    let migration = MIGRATIONS
        .iter()
        .find(|m| m.version == "0024_event_journal_session_seq")
        .unwrap();
    migration.apply_raw(&mut conn).unwrap();
    // Idempotent.
    migration.apply_raw(&mut conn).unwrap();

    let seq_of = |id: &str| -> Option<i64> {
        conn.query_row(
            "SELECT session_seq FROM event_journal WHERE event_id = ?1",
            [id],
            |row| row.get(0),
        )
        .unwrap()
    };
    assert_eq!(seq_of("a1"), Some(1));
    assert_eq!(seq_of("a2"), Some(2));
    assert_eq!(seq_of("a3"), Some(3));
    assert_eq!(seq_of("b1"), Some(1), "numbering is per session");
    assert_eq!(seq_of("r1"), None, "relayed legacy rows stay unnumbered");

    let index_exists: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = 'idx_event_journal_session_order'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(index_exists, 1);
}

#[tokio::test]
async fn file_databases_use_wal_with_normal_synchronous() {
    let dir = tempfile::tempdir().unwrap();
    let storage = SqliteStorage::connect(dir.path().join("journal.db"))
        .await
        .unwrap();
    let conn = storage.conn_for_test();
    let conn = conn.lock();
    let mode: String = conn
        .query_row("PRAGMA journal_mode", [], |row| row.get(0))
        .unwrap();
    let synchronous: i64 = conn
        .query_row("PRAGMA synchronous", [], |row| row.get(0))
        .unwrap();
    assert_eq!(mode.to_ascii_lowercase(), "wal");
    assert_eq!(synchronous, 1, "NORMAL");
}

// ══════════════════════════════════════════════════════════════════════
// ViewStore — scoped session browsing tests
// ══════════════════════════════════════════════════════════════════════

#[cfg(unix)]
#[tokio::test]
async fn migration_merges_legacy_noncanonical_workspace_groups() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("sessions.db");
    let storage = SqliteStorage::connect(db_path.clone()).await.unwrap();
    let plain = storage
        .create_session(None, Some("/workspace".into()), None, None)
        .await
        .unwrap();
    let legacy = storage
        .create_session(None, Some("/workspace".into()), None, None)
        .await
        .unwrap();
    let legacy_dot = storage
        .create_session(None, Some("/workspace".into()), None, None)
        .await
        .unwrap();
    let root = storage
        .create_session(None, Some("/".into()), None, None)
        .await
        .unwrap();
    let relative = storage
        .create_session(None, Some("/workspace".into()), None, None)
        .await
        .unwrap();
    {
        let conn = storage.conn_for_test();
        let conn = conn.lock();
        conn.execute(
            "UPDATE sessions SET cwd = '/workspace//' WHERE public_id = ?1",
            [&legacy.public_id],
        )
        .unwrap();
        conn.execute(
            "UPDATE sessions SET cwd = '/workspace/./' WHERE public_id = ?1",
            [&legacy_dot.public_id],
        )
        .unwrap();
        conn.execute(
            "UPDATE sessions SET cwd = '//' WHERE public_id = ?1",
            [&root.public_id],
        )
        .unwrap();
        conn.execute(
            "UPDATE sessions SET cwd = 'relative/workspace/' WHERE public_id = ?1",
            [&relative.public_id],
        )
        .unwrap();
        conn.execute(
            "DELETE FROM schema_migrations WHERE version = '0021_normalize_session_cwd_slashes'",
            [],
        )
        .unwrap();
    }
    drop(storage);

    let storage = SqliteStorage::connect(db_path).await.unwrap();
    let view: &dyn ViewStore = &storage;
    let (groups, next, total) = view
        .browse_session_groups(None, 10, 10, SessionScope::Root)
        .await
        .unwrap();
    assert_eq!(total, 5);
    assert!(next.is_none());
    assert_eq!(groups.len(), 3);
    let merged = groups
        .iter()
        .find(|group| group.cwd.as_deref() == Some("/workspace"))
        .unwrap();
    assert_eq!(merged.total_count, Some(3));
    assert_eq!(merged.sessions.len(), 3);
    assert!(groups.iter().any(|group| group.cwd.as_deref() == Some("/")));
    assert!(
        groups
            .iter()
            .any(|group| group.cwd.as_deref() == Some("relative/workspace/"))
    );
    let (page, count) = view
        .list_group_sessions(Some("/workspace".into()), None, 2, SessionScope::Root)
        .await
        .unwrap();
    assert_eq!(count, 3);
    assert_eq!(page.sessions.len(), 2);
    assert!(page.next_cursor.is_some());
    let (last_page, _) = view
        .list_group_sessions(
            Some("/workspace".into()),
            page.next_cursor,
            2,
            SessionScope::Root,
        )
        .await
        .unwrap();
    assert_eq!(last_page.sessions.len(), 1);
    assert!(last_page.next_cursor.is_none());
    assert_eq!(
        storage
            .get_session(&legacy.public_id)
            .await
            .unwrap()
            .unwrap()
            .cwd,
        Some("/workspace".into())
    );
    assert_eq!(
        storage
            .get_session(&plain.public_id)
            .await
            .unwrap()
            .unwrap()
            .cwd,
        Some("/workspace".into())
    );
    assert_eq!(
        storage
            .get_session(&legacy_dot.public_id)
            .await
            .unwrap()
            .unwrap()
            .cwd,
        Some("/workspace".into())
    );
}

async fn seed_scoped_sessions(storage: &SqliteStorage) -> (String, String, String, String) {
    let root_a = storage
        .create_session(
            Some("root-alpha".to_string()),
            Some("/workspace".into()),
            None,
            None,
        )
        .await
        .unwrap();
    let root_b = storage
        .create_session(
            Some("root-beta".to_string()),
            Some("/workspace".into()),
            None,
            None,
        )
        .await
        .unwrap();
    let user_fork = storage
        .create_session(
            Some("user-fork".to_string()),
            Some("/workspace".into()),
            Some(root_a.public_id.clone()),
            Some(ForkOrigin::User),
        )
        .await
        .unwrap();
    let delegate = storage
        .create_session(
            Some("delegate-child".to_string()),
            Some("/workspace".into()),
            Some(root_a.public_id.clone()),
            Some(ForkOrigin::Delegation),
        )
        .await
        .unwrap();

    (
        root_a.public_id,
        root_b.public_id,
        user_fork.public_id,
        delegate.public_id,
    )
}

fn session_ids(groups: &[querymt_agent_core::session::projection::SessionGroup]) -> Vec<String> {
    groups
        .iter()
        .flat_map(|group| {
            group
                .sessions
                .iter()
                .map(|session| session.session_id.clone())
        })
        .collect()
}

#[tokio::test]
async fn browse_session_groups_filters_by_scope_and_counts_after_filtering() {
    let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
    let (root_a, root_b, user_fork, delegate) = seed_scoped_sessions(&storage).await;
    let view: &dyn ViewStore = &storage;

    let (groups, _, total) = view
        .browse_session_groups(None, 20, 10, SessionScope::All)
        .await
        .unwrap();
    assert_eq!(total, 4);
    assert_eq!(session_ids(&groups).len(), 4);

    let (groups, _, total) = view
        .browse_session_groups(None, 20, 10, SessionScope::Root)
        .await
        .unwrap();
    assert_eq!(total, 2);
    assert_eq!(session_ids(&groups), vec![root_b.clone(), root_a.clone()]);
    assert_eq!(groups[0].total_count, Some(2));

    let (groups, _, total) = view
        .browse_session_groups(None, 20, 10, SessionScope::Forks)
        .await
        .unwrap();
    assert_eq!(total, 1);
    assert_eq!(session_ids(&groups), vec![user_fork.clone()]);

    let (groups, _, total) = view
        .browse_session_groups(None, 20, 10, SessionScope::Delegates)
        .await
        .unwrap();
    assert_eq!(total, 1);
    assert_eq!(session_ids(&groups), vec![delegate.clone()]);

    let (groups, _, total) = view
        .browse_session_groups(None, 20, 10, SessionScope::Children)
        .await
        .unwrap();
    assert_eq!(total, 2);
    assert_eq!(session_ids(&groups), vec![delegate, user_fork]);
}

#[tokio::test]
async fn browse_session_groups_marks_only_user_forks_as_children() {
    let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
    let root_with_user_fork = storage
        .create_session(
            Some("root-with-user-fork".to_string()),
            Some("/workspace".into()),
            None,
            None,
        )
        .await
        .unwrap();
    storage
        .create_session(
            Some("user-fork".to_string()),
            Some("/workspace".into()),
            Some(root_with_user_fork.public_id.clone()),
            Some(ForkOrigin::User),
        )
        .await
        .unwrap();
    let root_with_delegate_only = storage
        .create_session(
            Some("root-with-delegate-only".to_string()),
            Some("/workspace".into()),
            None,
            None,
        )
        .await
        .unwrap();
    storage
        .create_session(
            Some("delegate-child".to_string()),
            Some("/workspace".into()),
            Some(root_with_delegate_only.public_id.clone()),
            Some(ForkOrigin::Delegation),
        )
        .await
        .unwrap();
    let view: &dyn ViewStore = &storage;

    let (groups, _, _) = view
        .browse_session_groups(None, 20, 20, SessionScope::Root)
        .await
        .unwrap();
    let sessions: Vec<_> = groups
        .iter()
        .flat_map(|group| group.sessions.iter())
        .collect();

    let root_with_user_fork_item = sessions
        .iter()
        .find(|session| session.session_id == root_with_user_fork.public_id)
        .unwrap();
    assert!(root_with_user_fork_item.has_children);
    assert_eq!(root_with_user_fork_item.fork_count, 1);

    let root_with_delegate_only_item = sessions
        .iter()
        .find(|session| session.session_id == root_with_delegate_only.public_id)
        .unwrap();
    assert!(!root_with_delegate_only_item.has_children);
    assert_eq!(root_with_delegate_only_item.fork_count, 0);
}

#[tokio::test]
async fn list_session_children_returns_user_forks_and_excludes_delegates() {
    let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
    let (root_a, _, user_fork, delegate) = seed_scoped_sessions(&storage).await;
    let view: &dyn ViewStore = &storage;

    let (group, total) = view.list_session_children(root_a, None, 20).await.unwrap();

    assert_eq!(total, 1);
    assert_eq!(group.total_count, Some(1));
    assert_eq!(group.sessions[0].fork_count, 0);
    assert_eq!(session_ids(&[group]), vec![user_fork.clone()]);
    assert_ne!(delegate, user_fork);
}

#[tokio::test]
async fn list_session_children_returns_empty_group_for_missing_parent() {
    let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
    let view: &dyn ViewStore = &storage;

    let (group, total) = view
        .list_session_children("missing-parent".to_string(), None, 20)
        .await
        .unwrap();

    assert_eq!(total, 0);
    assert_eq!(group.total_count, Some(0));
    assert!(group.sessions.is_empty());
    assert!(group.next_cursor.is_none());
}

#[tokio::test]
async fn group_sessions_scope_filtering_respects_cursors_and_counts() {
    let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
    let (root_a, root_b, _, _) = seed_scoped_sessions(&storage).await;
    let view: &dyn ViewStore = &storage;

    let (group, total) = view
        .list_group_sessions(Some("/workspace".to_string()), None, 1, SessionScope::Root)
        .await
        .unwrap();
    assert_eq!(total, 2);
    assert_eq!(group.total_count, Some(2));
    assert_eq!(group.sessions.len(), 1);
    assert_eq!(group.sessions[0].session_id, root_b);
    assert_eq!(group.next_cursor.as_deref(), Some("1"));

    let (group, total) = view
        .list_group_sessions(
            Some("/workspace".to_string()),
            group.next_cursor,
            1,
            SessionScope::Root,
        )
        .await
        .unwrap();
    assert_eq!(total, 2);
    assert_eq!(group.sessions[0].session_id, root_a);
    assert!(group.next_cursor.is_none());
}

#[tokio::test]
async fn the_renamed_title_persists_and_is_searchable() {
    use querymt_agent_core::session::domain::IntentSnapshot;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("titles.sqlite");
    let storage = SqliteStorage::connect(path.clone()).await.unwrap();
    let session = storage
        .create_session(None, None, None, None)
        .await
        .unwrap();
    let id = &session.public_id;
    let intent = storage
        .create_and_set_current_intent_snapshot(
            id,
            IntentSnapshot {
                id: 0,
                session_id: session.id,
                task_id: None,
                summary: "Investigate the scheduler".into(),
                constraints: None,
                next_step_hint: None,
                revision: 1,
                source: "user_prompt".into(),
                source_ref: None,
                created_at: time::OffsetDateTime::now_utc(),
            },
        )
        .await
        .unwrap();
    let search = |storage: &SqliteStorage, term: &str| {
        let storage = storage.clone();
        let term = term.to_owned();
        async move {
            let (groups, _, total) = storage
                .search_sessions(term, None, 10, SessionScope::Root)
                .await
                .unwrap();
            assert!(total <= 1);
            groups
                .into_iter()
                .flat_map(|group| group.sessions)
                .next()
                .and_then(|row| row.name.or(row.title))
        }
    };
    storage
        .set_session_name(id, Some("Manual tangerine".into()))
        .await
        .unwrap();
    assert_eq!(
        search(&storage, "tangerine").await.as_deref(),
        Some("Manual tangerine")
    );
    let written = storage
        .set_session_name_with_title(id, Some("Manual blueberry".into()))
        .await
        .unwrap();
    drop(storage);

    let storage = SqliteStorage::connect(path).await.unwrap();
    assert_eq!(written.title.as_deref(), Some("Manual blueberry"));
    assert_eq!(search(&storage, "blueberry").await, written.title);
    assert_eq!(search(&storage, "tangerine").await, None);
    assert_eq!(search(&storage, "scheduler").await, written.title);
    let row = storage.get_session(id).await.unwrap().unwrap();
    let rfc3339 = &time::format_description::well_known::Rfc3339;
    assert_eq!(
        row.updated_at.unwrap().format(rfc3339).unwrap(),
        written.updated_at
    );

    // A generated title stays below the name and only a current one is stored.
    let named = storage.get_session_title(id).await.unwrap().unwrap();
    assert!(named.named);
    let generated = "Generated mango";
    let generate = |revision| storage.set_generated_title(id, revision, generated.into());
    let below = generate(named.revision).await.unwrap().unwrap();
    assert_eq!(below.title, written.title);
    assert_eq!(below.updated_at, written.updated_at);
    assert!(generate(named.revision).await.unwrap().is_none());
    assert_eq!(search(&storage, "mango").await, None);

    let reset = storage.set_session_name_with_title(id, None).await.unwrap();
    assert_eq!(reset.title.as_deref(), Some(generated));
    assert_eq!(search(&storage, "mango").await, reset.title);
    let (rows, _, _) = storage
        .list_session_items(None, None, 10, SessionScope::Root)
        .await
        .unwrap();
    assert_eq!(rows[0].name, reset.title);
    storage
        .conn_for_test()
        .lock()
        .execute("UPDATE sessions SET generated_title = NULL", [])
        .unwrap();
    let title = storage.get_session_title(id).await.unwrap().unwrap().title;
    assert_eq!(title.as_deref(), Some("Investigate the scheduler"));
    assert_eq!(search(&storage, "mango").await, None);
    assert_eq!(search(&storage, "blueberry").await, None);
    assert_eq!(search(&storage, "scheduler").await, title);
    let row = storage.get_session(id).await.unwrap().unwrap();
    assert!(row.name.is_none());
    assert_eq!(
        row.updated_at.unwrap().format(rfc3339).unwrap(),
        reset.updated_at
    );
    assert_eq!(
        storage
            .get_initial_intent_snapshot(id)
            .await
            .unwrap()
            .unwrap()
            .id,
        intent.id
    );
}

#[tokio::test]
async fn search_sessions_filters_by_scope() {
    let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
    seed_scoped_sessions(&storage).await;
    let view: &dyn ViewStore = &storage;

    let (groups, _, total) = view
        .search_sessions("root".to_string(), None, 20, SessionScope::Root)
        .await
        .unwrap();
    assert_eq!(total, 2);
    assert!(
        groups
            .iter()
            .flat_map(|group| group.sessions.iter())
            .all(|session| session.parent_session_id.is_none())
    );

    let (groups, _, total) = view
        .search_sessions("delegate".to_string(), None, 20, SessionScope::Delegates)
        .await
        .unwrap();
    assert_eq!(total, 1);
    assert_eq!(
        groups[0].sessions[0].fork_origin.as_deref(),
        Some("delegation")
    );
}

// ══════════════════════════════════════════════════════════════════════
// ViewStore — get_recent_models_view tests
// ══════════════════════════════════════════════════════════════════════

fn set_session_updated_at(storage: &SqliteStorage, session_id: &str, updated_at: &str) {
    let conn = storage.conn_for_test();
    conn.lock()
        .execute(
            "UPDATE sessions SET updated_at = ?1 WHERE public_id = ?2",
            rusqlite::params![updated_at, session_id],
        )
        .unwrap();
}

#[tokio::test]
async fn session_lifecycle_storage_defaults_patches_and_cascades() {
    let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
    let session = storage
        .create_session(Some("lifecycle".into()), None, None, None)
        .await
        .unwrap();
    let sibling = storage
        .create_session(Some("sibling".into()), None, None, None)
        .await
        .unwrap();
    let store: &dyn SessionStore = &storage;
    assert!(store.supports_session_lifecycle());

    let before_activity = store
        .get_session(&session.public_id)
        .await
        .unwrap()
        .unwrap()
        .updated_at;
    let lifecycle_rows: i64 = storage
        .conn_for_test()
        .lock()
        .query_row("SELECT COUNT(*) FROM session_lifecycle", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(lifecycle_rows, 0, "new sessions are not backfilled");

    let initial = store
        .get_session_lifecycle(&session.public_id)
        .await
        .unwrap();
    assert!(!initial.resolved);
    assert!(!initial.archived);
    assert_eq!(initial.resolved_at, None);
    assert_eq!(initial.archived_at, None);

    let empty_patch = SessionLifecyclePatch::default();
    assert!(
        store
            .patch_session_lifecycle(&session.public_id, &empty_patch)
            .await
            .is_err()
    );
    let resolved_patch = SessionLifecyclePatch {
        resolved: Some(true),
        archived: None,
        ..Default::default()
    };
    let resolved = store
        .patch_session_lifecycle(&session.public_id, &resolved_patch)
        .await
        .unwrap();
    let repeated = store
        .patch_session_lifecycle(&session.public_id, &resolved_patch)
        .await
        .unwrap();
    assert!(resolved.resolved);
    assert_eq!(resolved.resolved_at, repeated.resolved_at);

    let archived = store
        .patch_session_lifecycle(
            &session.public_id,
            &SessionLifecyclePatch {
                resolved: None,
                archived: Some(true),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let reopened = store
        .patch_session_lifecycle(
            &session.public_id,
            &SessionLifecyclePatch {
                resolved: Some(false),
                archived: None,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(!reopened.resolved);
    assert_eq!(reopened.resolved_at, None);
    assert!(reopened.archived);
    assert_eq!(reopened.archived_at, archived.archived_at);

    // A late resolution leaves a reopened session open, and resolves one
    // nobody decided about.
    let late = SessionLifecyclePatch {
        resolved: Some(true),
        archived: None,
        unless_reopened: true,
    };
    let other = store.create_session(None, None, None, None).await.unwrap();
    let undecided = store
        .patch_session_lifecycle(&other.public_id, &late)
        .await
        .unwrap();
    assert!(undecided.resolved);
    let again = store
        .patch_session_lifecycle(&other.public_id, &late)
        .await
        .unwrap();
    assert_eq!(again.resolved_at, undecided.resolved_at);
    store
        .patch_session_lifecycle(
            &other.public_id,
            &SessionLifecyclePatch {
                resolved: Some(false),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let kept_open = store
        .patch_session_lifecycle(&other.public_id, &late)
        .await
        .unwrap();
    assert!(!kept_open.resolved);
    assert_eq!(
        store
            .get_session(&session.public_id)
            .await
            .unwrap()
            .unwrap()
            .updated_at,
        before_activity
    );

    let ids = vec![session.public_id.clone(), sibling.public_id.clone()];
    let batch = store.get_session_lifecycles(&ids).await.unwrap();
    assert!(batch[&session.public_id].archived);
    assert!(!batch[&sibling.public_id].resolved);
    assert_eq!(batch[&sibling.public_id].resolved_at, None);

    let views: &dyn ViewStore = &storage;
    assert!(views.supports_session_lifecycle());
    let listed = views.get_session_list_lifecycles(&ids).await.unwrap();
    assert_eq!(listed, batch);
    assert!(matches!(
        store.get_session_lifecycle("missing-session").await,
        Err(querymt_agent_core::session::error::SessionError::SessionNotFound(_))
    ));
    assert!(
        store
            .patch_session_lifecycle("missing-session", &resolved_patch)
            .await
            .is_err()
    );

    let internal_id: i64 = storage
        .conn_for_test()
        .lock()
        .query_row(
            "SELECT id FROM sessions WHERE public_id = ?1",
            rusqlite::params![session.public_id],
            |row| row.get(0),
        )
        .unwrap();
    store.delete_session(&session.public_id).await.unwrap();
    let remaining_lifecycle_rows: i64 = storage
        .conn_for_test()
        .lock()
        .query_row(
            "SELECT COUNT(*) FROM session_lifecycle WHERE session_id = ?1",
            rusqlite::params![internal_id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(remaining_lifecycle_rows, 0, "session deletion cascades");
}

#[tokio::test]
async fn session_pins_are_idempotent_and_cascade_without_activity_writes() {
    let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
    let session = storage
        .create_session(Some("pinned".into()), None, None, None)
        .await
        .unwrap();
    let store: &dyn SessionStore = &storage;
    assert!(store.supports_session_pins());
    let before_activity = store
        .get_session(&session.public_id)
        .await
        .unwrap()
        .unwrap()
        .updated_at;

    let (pinned, changed) = store
        .set_session_pinned(&session.public_id, true)
        .await
        .unwrap();
    assert!(changed);
    assert!(pinned.pinned);
    let pinned_at = pinned.pinned_at.expect("pin timestamp");
    let (repeated, changed) = store
        .set_session_pinned(&session.public_id, true)
        .await
        .unwrap();
    assert!(!changed);
    assert_eq!(repeated.pinned_at.as_deref(), Some(pinned_at.as_str()));

    assert_eq!(
        store
            .get_session(&session.public_id)
            .await
            .unwrap()
            .unwrap()
            .updated_at,
        before_activity
    );
    let (unpinned, changed) = store
        .set_session_pinned(&session.public_id, false)
        .await
        .unwrap();
    assert!(changed);
    assert!(!unpinned.pinned);
    assert_eq!(unpinned.pinned_at, None);
    let (_, changed) = store
        .set_session_pinned(&session.public_id, false)
        .await
        .unwrap();
    assert!(!changed);

    store
        .set_session_pinned(&session.public_id, true)
        .await
        .unwrap();
    let internal_id: i64 = storage
        .conn_for_test()
        .lock()
        .query_row(
            "SELECT id FROM sessions WHERE public_id = ?1",
            rusqlite::params![session.public_id],
            |row| row.get(0),
        )
        .unwrap();
    store.delete_session(&session.public_id).await.unwrap();
    let remaining_pin_rows: i64 = storage
        .conn_for_test()
        .lock()
        .query_row(
            "SELECT COUNT(*) FROM session_pins WHERE session_id = ?1",
            rusqlite::params![internal_id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(remaining_pin_rows, 0, "session deletion cascades pins");
}

#[tokio::test]
async fn session_lifecycle_state_survives_reopening_storage() {
    let db = tempfile::NamedTempFile::new().unwrap();
    let db_path = db.path().to_path_buf();
    let session_id;
    let expected;
    {
        let storage = SqliteStorage::connect(db_path.clone()).await.unwrap();
        let session = storage
            .create_session(Some("persist lifecycle".into()), None, None, None)
            .await
            .unwrap();
        session_id = session.public_id;
        expected = storage
            .patch_session_lifecycle(
                &session_id,
                &SessionLifecyclePatch {
                    resolved: Some(true),
                    archived: Some(true),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
    }

    let reopened = SqliteStorage::connect(db_path).await.unwrap();
    let actual = reopened.get_session_lifecycle(&session_id).await.unwrap();
    assert_eq!(actual, expected);
}

#[tokio::test]
async fn lifecycle_filters_apply_before_pages_counts_and_activity() {
    let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
    let newest_open = storage
        .create_session(
            Some("lifecycleprobe newest open".into()),
            Some("/lifecycle".into()),
            None,
            None,
        )
        .await
        .unwrap();
    let newest_archived = storage
        .create_session(
            Some("lifecycleprobe newest archived".into()),
            Some("/lifecycle".into()),
            None,
            None,
        )
        .await
        .unwrap();
    let resolved = storage
        .create_session(
            Some("lifecycleprobe resolved".into()),
            Some("/lifecycle".into()),
            None,
            None,
        )
        .await
        .unwrap();
    let older_open = storage
        .create_session(
            Some("lifecycleprobe older open".into()),
            Some("/lifecycle".into()),
            None,
            None,
        )
        .await
        .unwrap();
    let parent = storage
        .create_session(
            Some("lifecycleprobe parent".into()),
            Some("/children".into()),
            None,
            None,
        )
        .await
        .unwrap();
    let open_child = storage
        .create_session(
            Some("lifecycleprobe open child".into()),
            Some("/children".into()),
            Some(parent.public_id.clone()),
            Some(ForkOrigin::User),
        )
        .await
        .unwrap();
    let archived_child = storage
        .create_session(
            Some("lifecycleprobe archived child".into()),
            Some("/children".into()),
            Some(parent.public_id.clone()),
            Some(ForkOrigin::User),
        )
        .await
        .unwrap();

    set_session_updated_at(&storage, &newest_archived.public_id, "2025-04-01T00:00:00Z");
    set_session_updated_at(&storage, &resolved.public_id, "2025-03-01T00:00:00Z");
    set_session_updated_at(&storage, &newest_open.public_id, "2025-02-01T00:00:00Z");
    set_session_updated_at(&storage, &older_open.public_id, "2025-01-01T00:00:00Z");
    set_session_updated_at(&storage, &parent.public_id, "2024-12-01T00:00:00Z");
    set_session_updated_at(&storage, &open_child.public_id, "2024-11-01T00:00:00Z");
    set_session_updated_at(&storage, &archived_child.public_id, "2024-10-01T00:00:00Z");

    let store: &dyn SessionStore = &storage;
    store
        .patch_session_lifecycle(
            &newest_archived.public_id,
            &SessionLifecyclePatch {
                resolved: None,
                archived: Some(true),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    store
        .patch_session_lifecycle(
            &resolved.public_id,
            &SessionLifecyclePatch {
                resolved: Some(true),
                archived: None,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    store
        .patch_session_lifecycle(
            &archived_child.public_id,
            &SessionLifecyclePatch {
                resolved: None,
                archived: Some(true),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    store
        .patch_session_lifecycle(
            &parent.public_id,
            &SessionLifecyclePatch {
                resolved: Some(true),
                archived: None,
                ..Default::default()
            },
        )
        .await
        .unwrap();

    let filter = SessionLifecycleFilter {
        resolution: ResolutionFilter::Open,
        archive: ArchiveFilter::Excluded,
    };
    let views: &dyn ViewStore = &storage;

    let (items, next_cursor, total) = views
        .list_session_items_with_lifecycle(
            Some("/lifecycle".into()),
            None,
            1,
            SessionScope::All,
            filter,
        )
        .await
        .unwrap();
    assert_eq!(total, 2);
    assert_eq!(items[0].session_id, newest_open.public_id);
    assert_eq!(next_cursor.as_deref(), Some("1"));
    let (items, next_cursor, total) = views
        .list_session_items_with_lifecycle(
            Some("/lifecycle".into()),
            next_cursor,
            1,
            SessionScope::All,
            filter,
        )
        .await
        .unwrap();
    assert_eq!(total, 2);
    assert_eq!(items[0].session_id, older_open.public_id);
    assert!(next_cursor.is_none());

    let (archived_items, _, archived_total) = views
        .list_session_items_with_lifecycle(
            Some("/lifecycle".into()),
            None,
            10,
            SessionScope::All,
            SessionLifecycleFilter {
                resolution: ResolutionFilter::Any,
                archive: ArchiveFilter::Only,
            },
        )
        .await
        .unwrap();
    assert_eq!(archived_total, 1);
    assert_eq!(archived_items[0].session_id, newest_archived.public_id);

    let (resolved_items, _, resolved_total) = views
        .list_session_items_with_lifecycle(
            Some("/lifecycle".into()),
            None,
            10,
            SessionScope::All,
            SessionLifecycleFilter {
                resolution: ResolutionFilter::Resolved,
                archive: ArchiveFilter::Any,
            },
        )
        .await
        .unwrap();
    assert_eq!(resolved_total, 1);
    assert_eq!(resolved_items[0].session_id, resolved.public_id);

    let (group, total) = views
        .list_group_sessions_with_lifecycle(
            Some("/lifecycle".into()),
            None,
            1,
            SessionScope::All,
            filter,
        )
        .await
        .unwrap();
    assert_eq!(total, 2);
    assert_eq!(group.total_count, Some(2));
    assert_eq!(group.sessions[0].session_id, newest_open.public_id);
    assert_eq!(
        group.latest_activity.unwrap(),
        time::OffsetDateTime::parse(
            "2025-02-01T00:00:00Z",
            &time::format_description::well_known::Rfc3339,
        )
        .unwrap()
    );

    let (groups, _, total) = views
        .browse_session_groups_with_lifecycle(None, 10, 1, SessionScope::Root, filter)
        .await
        .unwrap();
    assert_eq!(total, 2);
    let workspace_group = groups
        .iter()
        .find(|group| group.cwd.as_deref() == Some("/lifecycle"))
        .unwrap();
    assert_eq!(workspace_group.total_count, Some(2));
    assert_eq!(
        workspace_group.sessions[0].session_id,
        newest_open.public_id
    );

    let (groups, _, total) = views
        .search_sessions_with_lifecycle(
            "lifecycleprobe".into(),
            None,
            1,
            SessionScope::Root,
            filter,
        )
        .await
        .unwrap();
    assert_eq!(total, 2);
    let first_page_ids = session_ids(&groups);
    assert_eq!(first_page_ids.len(), 1);
    assert!(!first_page_ids.contains(&newest_archived.public_id));
    assert!(!first_page_ids.contains(&resolved.public_id));

    let (groups, _, _) = views
        .search_sessions_with_lifecycle(
            "lifecycleprobe".into(),
            None,
            10,
            SessionScope::Root,
            filter,
        )
        .await
        .unwrap();
    let search_workspace = groups
        .iter()
        .find(|group| group.cwd.as_deref() == Some("/lifecycle"))
        .unwrap();
    assert_eq!(search_workspace.total_count, Some(2));
    assert_eq!(
        search_workspace.latest_activity.unwrap(),
        time::OffsetDateTime::parse(
            "2025-02-01T00:00:00Z",
            &time::format_description::well_known::Rfc3339,
        )
        .unwrap()
    );

    let (group, total) = views
        .list_session_children_with_lifecycle(parent.public_id.clone(), None, 10, filter)
        .await
        .unwrap();
    assert_eq!(total, 1);
    assert_eq!(group.sessions[0].session_id, open_child.public_id);

    let list_view = views
        .get_session_list_view_with_lifecycle(None, filter)
        .await
        .unwrap();
    assert_eq!(list_view.total_count, 3);
    assert_eq!(
        list_view
            .groups
            .iter()
            .map(|group| group.sessions.len())
            .sum::<usize>(),
        3
    );
    let listed_child = list_view
        .groups
        .iter()
        .flat_map(|group| group.sessions.iter())
        .find(|session| session.session_id == open_child.public_id)
        .expect("open child remains listed when its parent is filtered out");
    assert_eq!(
        listed_child.parent_session_id.as_deref(),
        Some(parent.public_id.as_str())
    );

    let (_, _, unfiltered_total) = views
        .search_sessions("lifecycleprobe".into(), None, 20, SessionScope::Root)
        .await
        .unwrap();
    assert_eq!(unfiltered_total, 5);
}

#[tokio::test]
async fn recent_models_view_reads_from_event_journal() {
    // This test verifies that get_recent_models_view reads from
    // event_journal (not the dropped legacy `events` table).
    let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();

    // Create a session so we can join on sessions.public_id
    let session = storage
        .create_session(
            None,
            Some(std::path::PathBuf::from("/home/user/project")),
            None,
            None,
        )
        .await
        .unwrap();
    let session_id = session.public_id;

    // Insert a ProviderChanged event into event_journal
    let journal: &dyn EventJournal = &storage;
    journal
        .append_durable(&NewDurableEvent {
            session_seq: None,
            session_id: session_id.clone(),
            origin: EventOrigin::Local,
            source_node: None,
            source_node_id: None,
            source_seq: None,
            kind: AgentEventKind::ProviderChanged {
                provider: "anthropic".to_string(),
                model: "claude-3-opus".to_string(),
                config_id: 1,
                context_limit: Some(200_000),
                provider_node_id: None,
                model_id: None,
                compact_at: None,
            },
        })
        .await
        .unwrap();

    // Query recent models — should find the one we just inserted
    let view: &dyn ViewStore = &storage;
    let result = view.get_recent_models_view(10).await.unwrap();

    // Flatten all workspace entries
    let all_entries: Vec<&RecentModelEntry> = result.by_workspace.values().flatten().collect();
    assert_eq!(
        all_entries.len(),
        1,
        "expected 1 recent model entry, got {}",
        all_entries.len()
    );
    assert_eq!(all_entries[0].provider, "anthropic");
    assert_eq!(all_entries[0].model, "claude-3-opus");
    assert_eq!(all_entries[0].use_count, 1);
}

#[tokio::test]
async fn recent_models_view_returns_empty_when_no_provider_changed_events() {
    let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();

    let view: &dyn ViewStore = &storage;
    let result = view.get_recent_models_view(10).await.unwrap();
    assert!(
        result.by_workspace.is_empty(),
        "expected empty recent models on fresh db"
    );
}

#[tokio::test]
async fn recent_models_view_respects_limit_per_workspace() {
    let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();

    let session = storage
        .create_session(
            None,
            Some(std::path::PathBuf::from("/workspace")),
            None,
            None,
        )
        .await
        .unwrap();
    let session_id = session.public_id;

    let journal: &dyn EventJournal = &storage;
    for (provider, model) in &[
        ("anthropic", "model-a"),
        ("openai", "model-b"),
        ("cohere", "model-c"),
    ] {
        journal
            .append_durable(&NewDurableEvent {
                session_seq: None,
                session_id: session_id.clone(),
                origin: EventOrigin::Local,
                source_node: None,
                source_node_id: None,
                source_seq: None,
                kind: AgentEventKind::ProviderChanged {
                    provider: provider.to_string(),
                    model: model.to_string(),
                    config_id: 1,
                    context_limit: None,
                    provider_node_id: None,
                    model_id: None,
                    compact_at: None,
                },
            })
            .await
            .unwrap();
    }

    let view: &dyn ViewStore = &storage;
    let result = view.get_recent_models_view(2).await.unwrap();

    // Each workspace should have at most 2 entries
    for entries in result.by_workspace.values() {
        assert!(
            entries.len() <= 2,
            "expected at most 2 entries per workspace, got {}",
            entries.len()
        );
    }
}

#[tokio::test]
async fn journal_preserves_remote_origin_and_source_node() {
    let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
    let journal: &dyn EventJournal = &storage;

    journal
        .append_durable(&NewDurableEvent {
            session_seq: None,
            session_id: "s1".to_string(),
            origin: EventOrigin::Remote,
            source_node: Some("peer-42".to_string()),
            source_node_id: None,
            source_seq: None,
            kind: AgentEventKind::SessionCreated,
        })
        .await
        .unwrap();

    let events = journal.load_session_stream("s1", None, None).await.unwrap();
    assert_eq!(events.len(), 1);
    assert!(matches!(events[0].origin, EventOrigin::Remote));
    assert_eq!(events[0].source_node.as_deref(), Some("peer-42"));
}

#[tokio::test]
async fn remote_bookmark_point_lookup_round_trip() {
    let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
    let bookmark = RemoteSessionBookmark {
        session_id: "s-rem".to_string(),
        node_id: "node-1".to_string(),
        peer_label: "remote-host".to_string(),
        cwd: Some("/remote/dir".to_string()),
        created_at: 42,
        title: Some("My remote session".to_string()),
        fork_origin: None,
    };
    storage
        .save_remote_session_bookmark(&bookmark)
        .await
        .unwrap();

    let got = storage
        .get_remote_session_bookmark("s-rem")
        .await
        .unwrap()
        .expect("bookmark must round-trip through the store");
    assert_eq!(got, bookmark);
}

#[tokio::test]
async fn remote_bookmark_fork_origin_round_trips_and_survives_later_saves() {
    let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
    let mut bookmark = RemoteSessionBookmark {
        session_id: "s-del".to_string(),
        node_id: "node-1".to_string(),
        peer_label: "remote-host".to_string(),
        cwd: None,
        created_at: 42,
        title: None,
        fork_origin: Some(ForkOrigin::Delegation),
    };
    storage
        .save_remote_session_bookmark(&bookmark)
        .await
        .unwrap();
    let got = storage
        .get_remote_session_bookmark("s-del")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(got.fork_origin, Some(ForkOrigin::Delegation));

    // A later save that does not carry an origin must not erase it.
    bookmark.fork_origin = None;
    bookmark.title = Some("renamed".to_string());
    storage
        .save_remote_session_bookmark(&bookmark)
        .await
        .unwrap();
    let listed = storage.list_remote_session_bookmarks().await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].fork_origin, Some(ForkOrigin::Delegation));
    assert_eq!(listed[0].title.as_deref(), Some("renamed"));
}

/// A session a remote delegator opened here has the delegation origin but no
/// parent row. It is a delegate, never a root user session.
#[tokio::test]
async fn delegated_session_without_a_parent_is_not_a_root_session() {
    let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
    let root = storage
        .create_session(Some("root".into()), Some("/workspace".into()), None, None)
        .await
        .unwrap();
    let orphan = storage
        .create_session(
            Some("remote-delegate".into()),
            Some("/workspace".into()),
            None,
            Some(ForkOrigin::Delegation),
        )
        .await
        .unwrap();
    let view: &dyn ViewStore = &storage;

    let (groups, _, total) = view
        .browse_session_groups(None, 20, 10, SessionScope::Root)
        .await
        .unwrap();
    assert_eq!(total, 1);
    assert_eq!(session_ids(&groups), vec![root.public_id.clone()]);

    let (groups, _, total) = view
        .browse_session_groups(None, 20, 10, SessionScope::Delegates)
        .await
        .unwrap();
    assert_eq!(total, 1);
    assert_eq!(session_ids(&groups), vec![orphan.public_id.clone()]);
}

#[tokio::test]
async fn remote_bookmark_point_lookup_missing_returns_none() {
    let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
    let got = storage.get_remote_session_bookmark("absent").await.unwrap();
    assert_eq!(got, None);
}

fn schema_ensure_source_cwd(conn: &mut Connection) {
    crate::session::schema::ensure_workspace_source_cwd(conn).unwrap();
    crate::session::schema::ensure_workspace_handoff(conn).unwrap();
}

/// Frozen `init_schema` DDL from commit 6c152f18: what a database got when it
/// applied `0001_initial_reset` before later tables were added to `init_schema`.
const LEGACY_BASELINE_SCHEMA: &str =
    include_str!("../../../tests/fixtures/schema_0001_baseline.sql");

/// Schema differences between a fresh install and a legacy upgrade that are
/// understood and harmless. Each entry is the exact line printed by
/// `schema_snapshot`, with a comment saying why it is benign. Anything else
/// that differs needs a real migration, not an entry here.
const KNOWN_BENIGN_DRIFT: &[&str] = &[];

fn collapse_whitespace(sql: &str) -> String {
    sql.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Order-insensitive description of every schema object, so `ALTER TABLE ADD
/// COLUMN` (which appends) compares equal to a fresh `CREATE TABLE`.
fn schema_snapshot(conn: &Connection) -> std::collections::BTreeSet<String> {
    let mut out = std::collections::BTreeSet::new();
    let mut objects = conn
        .prepare(
            "SELECT type, name, tbl_name, COALESCE(sql, '') FROM sqlite_master \
             WHERE name NOT LIKE 'sqlite_%'",
        )
        .unwrap();
    let rows: Vec<(String, String, String, String)> = objects
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();

    for (kind, name, tbl_name, sql) in rows {
        match kind.as_str() {
            "table" => {
                out.insert(format!("table {name}"));
                let mut cols = conn
                    .prepare(
                        "SELECT name, type, \"notnull\", dflt_value, pk, hidden \
                         FROM pragma_table_xinfo(?1)",
                    )
                    .unwrap();
                let col_rows: Vec<String> = cols
                    .query_map([&name], |r| {
                        Ok(format!(
                            "column {name}.{} type={} notnull={} default={:?} pk={} hidden={}",
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, i64>(2)?,
                            r.get::<_, Option<String>>(3)?,
                            r.get::<_, i64>(4)?,
                            r.get::<_, i64>(5)?,
                        ))
                    })
                    .unwrap()
                    .collect::<Result<_, _>>()
                    .unwrap();
                out.extend(col_rows);
                let mut fks = conn
                    .prepare(
                        "SELECT \"from\", \"table\", \"to\", on_delete FROM pragma_foreign_key_list(?1)",
                    )
                    .unwrap();
                let fk_rows: Vec<String> = fks
                    .query_map([&name], |r| {
                        Ok(format!(
                            "fk {name}.{} -> {}.{:?} on_delete={}",
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, Option<String>>(2)?,
                            r.get::<_, String>(3)?,
                        ))
                    })
                    .unwrap()
                    .collect::<Result<_, _>>()
                    .unwrap();
                out.extend(fk_rows);
            }
            "index" => {
                let (unique, partial): (i64, i64) = conn
                    .query_row(
                        "SELECT \"unique\", partial FROM pragma_index_list(?1) WHERE name = ?2",
                        [&tbl_name, &name],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .unwrap();
                let mut cols = conn
                    .prepare(
                        "SELECT COALESCE(name, '<expr>'), desc FROM pragma_index_xinfo(?1) \
                         WHERE key = 1 ORDER BY seqno",
                    )
                    .unwrap();
                let col_list: Vec<String> = cols
                    .query_map([&name], |r| {
                        Ok(format!(
                            "{} desc={}",
                            r.get::<_, String>(0)?,
                            r.get::<_, i64>(1)?
                        ))
                    })
                    .unwrap()
                    .collect::<Result<_, _>>()
                    .unwrap();
                let predicate = if partial == 1 {
                    let upper = sql.to_uppercase();
                    upper
                        .find(" WHERE ")
                        .map(|i| collapse_whitespace(&sql[i + 7..]))
                        .unwrap_or_default()
                } else {
                    String::new()
                };
                out.insert(format!(
                    "index {name} on {tbl_name} unique={unique} cols=[{}] where=[{predicate}]",
                    col_list.join(", ")
                ));
            }
            "trigger" => {
                out.insert(format!("trigger {name}: {}", collapse_whitespace(&sql)));
            }
            _ => {}
        }
    }
    out
}

/// A table or index added to `init_schema` only reaches databases created after
/// that change; existing databases need a migration. This test models a legacy
/// install (the 0001 baseline) and requires that running every migration yields
/// the same schema as a fresh install.
#[test]
fn legacy_baseline_upgrade_matches_fresh_install() {
    let mut legacy = Connection::open_in_memory().unwrap();
    legacy.execute("PRAGMA foreign_keys = ON;", []).unwrap();
    legacy.execute_batch(LEGACY_BASELINE_SCHEMA).unwrap();
    legacy
        .execute_batch(
            "INSERT INTO sessions(id, public_id, name, created_at, updated_at) VALUES
             (1, 'named', 'Legacy marigold', '2025-01-01T00:00:00Z', '2025-01-02T00:00:00Z'),
             (2, 'unnamed', NULL, '2025-01-01T00:00:00Z', '2025-01-02T00:00:00Z');",
        )
        .unwrap();
    legacy
        .execute_batch(
            "CREATE TABLE schema_migrations (
                 version TEXT PRIMARY KEY,
                 applied_at INTEGER NOT NULL
             );
             INSERT INTO schema_migrations (version, applied_at) VALUES ('0001_initial_reset', 0);",
        )
        .unwrap();
    apply_migrations(&mut legacy).expect("upgrade legacy baseline");
    // Titles and activity survive, and stored sessions get no automatic title.
    let titles: Vec<(Option<String>, Option<String>, String, bool)> = legacy
        .prepare(
            "SELECT name, generated_title, updated_at, title_attempted FROM sessions ORDER BY id",
        )
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    let updated_at = "2025-01-02T00:00:00Z".to_owned();
    assert_eq!(
        titles,
        [
            (
                Some("Legacy marigold".into()),
                None,
                updated_at.clone(),
                true
            ),
            (None, None, updated_at, true)
        ]
    );

    let mut fresh = Connection::open_in_memory().unwrap();
    fresh.execute("PRAGMA foreign_keys = ON;", []).unwrap();
    apply_migrations(&mut fresh).expect("fresh install");

    let upgraded = schema_snapshot(&legacy);
    let fresh = schema_snapshot(&fresh);
    // Both hold the session message read indexes and not the old
    // session_id-only index (migration 0037).
    for (label, snapshot) in [("upgraded", &upgraded), ("fresh", &fresh)] {
        let has = |name: &str| {
            snapshot
                .iter()
                .any(|l| l.starts_with(&format!("index {name} on ")))
        };
        assert!(
            has("idx_messages_session_order"),
            "{label}: missing order index"
        );
        assert!(
            has("idx_message_parts_prompt"),
            "{label}: missing prompt index"
        );
        assert!(
            !has("idx_messages_session"),
            "{label}: old index still present"
        );
    }
    let benign: std::collections::BTreeSet<String> =
        KNOWN_BENIGN_DRIFT.iter().map(|s| s.to_string()).collect();

    let missing_after_upgrade: Vec<_> = fresh
        .difference(&upgraded)
        .filter(|l| !benign.contains(*l))
        .collect();
    let only_after_upgrade: Vec<_> = upgraded
        .difference(&fresh)
        .filter(|l| !benign.contains(*l))
        .collect();

    assert!(
        missing_after_upgrade.is_empty() && only_after_upgrade.is_empty(),
        "schema drift between fresh install and legacy upgrade.\n\
         On a fresh install but missing after upgrade (add a migration):\n  {}\n\
         Present after upgrade but not on a fresh install:\n  {}",
        missing_after_upgrade
            .iter()
            .map(|s| s.as_str())
            .collect::<Vec<_>>()
            .join("\n  "),
        only_after_upgrade
            .iter()
            .map(|s| s.as_str())
            .collect::<Vec<_>>()
            .join("\n  "),
    );
}

/// Build a database that looks like one created before the junction tables
/// existed: every migration applied except 0035, junction tables absent.
fn legacy_db_without_knowledge_junctions() -> Connection {
    let mut conn = Connection::open_in_memory().unwrap();
    conn.execute("PRAGMA foreign_keys = ON;", []).unwrap();
    conn.execute_batch(
        "CREATE TABLE schema_migrations (
             version TEXT PRIMARY KEY,
             applied_at INTEGER NOT NULL
         );",
    )
    .unwrap();
    for migration in MIGRATIONS
        .iter()
        .filter(|m| m.version != "0035_knowledge_junction_tables")
    {
        migration.apply_raw(&mut conn).unwrap();
        conn.execute(
            "INSERT INTO schema_migrations (version, applied_at) VALUES (?1, 0)",
            [migration.version],
        )
        .unwrap();
    }
    conn.execute_batch(
        "DROP TABLE IF EXISTS knowledge_entry_entities;
         DROP TABLE IF EXISTS knowledge_entry_topics;",
    )
    .unwrap();
    conn
}

fn insert_knowledge_entry(conn: &Connection, public_id: &str, entities: &str, topics: &str) {
    conn.execute(
        "INSERT INTO knowledge_entries
            (public_id, scope, source, summary, entities_json, topics_json, created_at)
         VALUES (?1, 'global', 'test', 'summary', ?2, ?3, '2026-01-01T00:00:00Z')",
        rusqlite::params![public_id, entities, topics],
    )
    .unwrap();
}

#[test]
fn knowledge_junction_migration_creates_tables_and_backfills_entries() {
    let mut conn = legacy_db_without_knowledge_junctions();
    insert_knowledge_entry(&conn, "e1", r#"["Tokio","Serde"]"#, r#"["Async Runtimes"]"#);
    insert_knowledge_entry(&conn, "e2", "[]", "[]");

    apply_migrations(&mut conn).expect("apply 0035");

    let entities: Vec<(String, String)> = conn
        .prepare("SELECT entity, entity_normalized FROM knowledge_entry_entities ORDER BY entity")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(
        entities,
        vec![
            (
                "Serde".to_string(),
                querymt_agent_core::knowledge::text_processing::normalize_term("Serde")
            ),
            (
                "Tokio".to_string(),
                querymt_agent_core::knowledge::text_processing::normalize_term("Tokio")
            ),
        ]
    );
    let topics: Vec<(String, String)> = conn
        .prepare("SELECT topic, topic_normalized FROM knowledge_entry_topics")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(
        topics,
        vec![(
            "Async Runtimes".to_string(),
            querymt_agent_core::knowledge::text_processing::normalize_term("Async Runtimes")
        )]
    );
}

#[test]
fn knowledge_junction_migration_is_idempotent_and_skips_malformed_json() {
    let mut conn = legacy_db_without_knowledge_junctions();
    insert_knowledge_entry(&conn, "good", r#"["Tokio"]"#, r#"["async"]"#);
    insert_knowledge_entry(&conn, "bad", "not json", "[]");

    apply_migrations(&mut conn).expect("apply 0035 despite malformed entry");

    // Re-run the migration body directly: must not duplicate rows.
    let migration = MIGRATIONS
        .iter()
        .find(|m| m.version == "0035_knowledge_junction_tables")
        .unwrap();
    migration.apply_raw(&mut conn).expect("second run");

    let count = |table: &str| -> i64 {
        conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
            .unwrap()
    };
    assert_eq!(count("knowledge_entry_entities"), 1);
    assert_eq!(count("knowledge_entry_topics"), 1);
}

/// Apply 0035, re-run it, and return (entity rows, topic rows).
fn run_junction_migration_twice(mut conn: Connection) -> (i64, i64) {
    apply_migrations(&mut conn).expect("apply 0035");
    let migration = MIGRATIONS
        .iter()
        .find(|m| m.version == "0035_knowledge_junction_tables")
        .unwrap();
    migration.apply_raw(&mut conn).expect("second run");
    let count = |table: &str| -> i64 {
        conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
            .unwrap()
    };
    (
        count("knowledge_entry_entities"),
        count("knowledge_entry_topics"),
    )
}

#[test]
fn knowledge_junction_migration_backfills_entities_when_topics_malformed() {
    let conn = legacy_db_without_knowledge_junctions();
    insert_knowledge_entry(&conn, "e", r#"["Tokio"]"#, "not json");
    assert_eq!(run_junction_migration_twice(conn), (1, 0));
}

#[test]
fn knowledge_junction_migration_backfills_topics_when_entities_malformed() {
    let conn = legacy_db_without_knowledge_junctions();
    insert_knowledge_entry(&conn, "e", "not json", r#"["async"]"#);
    assert_eq!(run_junction_migration_twice(conn), (0, 1));
}

#[tokio::test]
async fn knowledge_query_finds_backfilled_entries_after_upgrade() {
    use crate::knowledge::sqlite::SqliteKnowledgeStore;
    use querymt_agent_core::knowledge::{KnowledgeStore, QueryOpts, RetrievalMode};

    let mut conn = legacy_db_without_knowledge_junctions();
    insert_knowledge_entry(&conn, "e1", r#"["tokio"]"#, r#"["async"]"#);
    apply_migrations(&mut conn).unwrap();

    let store = SqliteKnowledgeStore::new(std::sync::Arc::new(parking_lot::Mutex::new(conn)));
    // The entry summary does not mention "tokio", so only the backfilled
    // entity junction row can make Hybrid retrieval find it.
    let result = store
        .query(
            "global",
            "tokio",
            QueryOpts {
                retrieval_mode: RetrievalMode::Hybrid,
                ..Default::default()
            },
        )
        .await
        .expect("query must not fail with missing junction tables");
    assert_eq!(result.entries.len(), 1);
}

// ══════════════════════════════════════════════════════════════════════
// Storage failure isolation (session-storage-reliability)
// ══════════════════════════════════════════════════════════════════════

async fn assert_storage_still_serves(storage: &SqliteStorage, session_id: &str) {
    let loaded = storage.get_session(session_id).await.unwrap();
    assert!(loaded.is_some(), "session load must succeed");
    let appended = storage
        .append_durable(&new_durable(session_id, AgentEventKind::Cancelled))
        .await
        .expect("event append must succeed");
    assert_eq!(appended.session_id, session_id);
    let listed = storage.list_sessions().await.unwrap();
    assert!(listed.iter().any(|s| s.public_id == session_id));
}

#[tokio::test]
async fn storage_keeps_working_after_an_operation_panics() {
    let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
    let session = storage
        .create_session(None, None, None, None)
        .await
        .unwrap();

    let result: SessionResult<()> = storage
        .run_blocking_session(|_conn| panic!("injected storage panic"))
        .await;
    assert!(result.is_err(), "the panicking operation must fail");

    assert_storage_still_serves(&storage, &session.public_id).await;
}

#[tokio::test]
async fn storage_keeps_working_after_an_operation_returns_an_error() {
    let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
    let session = storage
        .create_session(None, None, None, None)
        .await
        .unwrap();

    let result: SessionResult<()> = storage
        .run_blocking(|conn| conn.execute_batch("SELECT * FROM table_that_does_not_exist"))
        .await;
    assert!(matches!(
        result,
        Err(querymt_agent_core::session::error::SessionError::Database(
            _
        ))
    ));

    assert_storage_still_serves(&storage, &session.public_id).await;
}

#[tokio::test]
async fn panicked_storage_task_is_reported_as_a_task_failure() {
    use std::error::Error as _;

    let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
    let err = storage
        .run_blocking_session::<_, ()>(|_conn| panic!("injected storage panic"))
        .await
        .unwrap_err();

    assert!(
        matches!(
            err,
            querymt_agent_core::session::error::SessionError::TaskFailed(_)
        ),
        "expected TaskFailed, got {err:?}"
    );
    let source = err.source().expect("task failure keeps its source");
    assert!(
        source.downcast_ref::<tokio::task::JoinError>().is_some(),
        "source must be the join error"
    );
}

// ══════════════════════════════════════════════════════════════════════
// Compatibility with databases written before the crate split (task 5.3)
// ══════════════════════════════════════════════════════════════════════

/// `tests/fixtures/phase0_session.db` was written by the Phase 0 build
/// (`1c26c972`, before the crate split): one session, two messages and two
/// durable events. A build after the split must open it and read it back.
#[tokio::test]
async fn existing_database_opens_after_crate_split() {
    use querymt_agent_core::session::backend::StorageBackend;
    let fixture =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/phase0_session.db");
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("sessions.db");
    std::fs::copy(&fixture, &db).expect("copy fixture database");

    let storage = SqliteStorage::connect(db).await.expect("open old database");

    let sessions = storage.list_sessions().await.expect("list sessions");
    assert_eq!(sessions.len(), 1);
    let session = &sessions[0];
    assert_eq!(session.public_id, "01a1dbe6-9276-7568-9390-0e4b4b9e3864");
    assert_eq!(session.name.as_deref(), Some("fixture"));

    let history = storage
        .get_history(&session.public_id)
        .await
        .expect("read history");
    assert_eq!(history.len(), 2);
    assert_eq!(history[0].role, ChatRole::User);
    assert_eq!(history[1].role, ChatRole::Assistant);
    assert!(matches!(
        &history[0].parts[0],
        MessagePart::Text { content } if content == "hello fixture"
    ));

    let events = storage
        .event_journal()
        .load_session_stream(&session.public_id, None, None)
        .await
        .expect("read events");
    assert_eq!(events.len(), 2);
    assert!(matches!(events[0].kind, AgentEventKind::SessionCreated));
    assert!(matches!(events[1].kind, AgentEventKind::Cancelled));
    assert!(events[0].stream_seq < events[1].stream_seq);

    // The old database is still writable through the new code.
    storage
        .event_journal()
        .append_durable(&NewDurableEvent {
            session_seq: None,
            session_id: session.public_id.clone(),
            origin: EventOrigin::Local,
            source_node: None,
            source_node_id: None,
            source_seq: None,
            kind: AgentEventKind::Cancelled,
        })
        .await
        .expect("append to old database");
    let after = storage
        .event_journal()
        .load_session_stream(&session.public_id, None, None)
        .await
        .unwrap();
    assert_eq!(after.len(), 3);
}

// ---------------------------------------------------------------------------
// Session prompt records, message read indexes, read cache and spans
// ---------------------------------------------------------------------------

use super::session_store::{HISTORY_MESSAGES_SQL, HISTORY_PARTS_SQL, USER_PROMPTS_SQL};
use querymt_agent_core::session::prompt_records::user_prompt_records;

fn text_blocks(text: &str) -> Vec<ContentBlock> {
    vec![ContentBlock::Text(TextContent::new(text))]
}

fn stored_message(
    session_id: &str,
    id: &str,
    role: ChatRole,
    parts: Vec<MessagePart>,
    created_at: i64,
) -> AgentMessage {
    AgentMessage {
        id: id.to_string(),
        session_id: session_id.to_string(),
        role,
        parts,
        created_at,
        parent_message_id: None,
        source_provider: None,
        source_model: None,
    }
}

fn prompt_message(session_id: &str, id: &str, text: &str, created_at: i64) -> AgentMessage {
    stored_message(
        session_id,
        id,
        ChatRole::User,
        vec![MessagePart::Prompt {
            blocks: text_blocks(text),
        }],
        created_at,
    )
}

fn assistant_message(session_id: &str, id: &str, created_at: i64) -> AgentMessage {
    stored_message(
        session_id,
        id,
        ChatRole::Assistant,
        vec![MessagePart::Text {
            content: format!("reply {id}"),
        }],
        created_at,
    )
}

fn tool_result_message(
    session_id: &str,
    id: &str,
    payload: String,
    created_at: i64,
) -> AgentMessage {
    stored_message(
        session_id,
        id,
        ChatRole::User,
        vec![MessagePart::ToolResult {
            call_id: format!("call-{id}"),
            content: vec![querymt::chat::ToolResultPart::text(payload)],
            is_error: false,
            tool_name: Some("read".to_string()),
            tool_arguments: None,
            compacted_at: None,
        }],
        created_at,
    )
}

async fn store_all(storage: &SqliteStorage, session_id: &str, messages: Vec<AgentMessage>) {
    for message in messages {
        storage.add_message(session_id, message).await.unwrap();
    }
}

async fn new_session_id(storage: &SqliteStorage) -> String {
    storage
        .create_session(None, None, None, None)
        .await
        .unwrap()
        .public_id
}

#[tokio::test]
async fn same_second_messages_keep_insertion_order() {
    let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
    let sid = new_session_id(&storage).await;
    // Ids are not alphabetical, so only insertion order can explain the result.
    store_all(
        &storage,
        &sid,
        vec![
            prompt_message(&sid, "zz-first", "one", 100),
            prompt_message(&sid, "aa-second", "two", 100),
            prompt_message(&sid, "mm-third", "three", 100),
        ],
    )
    .await;

    let history = storage.get_history(&sid).await.unwrap();
    let ids: Vec<&str> = history.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids, ["zz-first", "aa-second", "mm-third"]);

    let records = storage.get_user_prompts(&sid, None).await.unwrap();
    for (index, record) in records.iter().enumerate() {
        assert_eq!(record.message_order, index as u64);
        assert_eq!(record.message_id, history[index].id);
    }
    assert_eq!(records.len(), 3);
}

#[tokio::test]
async fn prompt_and_steering_messages_produce_records() {
    let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
    let sid = new_session_id(&storage).await;
    store_all(
        &storage,
        &sid,
        vec![
            stored_message(
                &sid,
                "prompt-1",
                ChatRole::User,
                vec![MessagePart::Prompt {
                    blocks: vec![
                        ContentBlock::Text(TextContent::new("look")),
                        ContentBlock::Image(ImageContent::new("AQID", "image/png")),
                    ],
                }],
                10,
            ),
            stored_message(
                &sid,
                "assistant-1",
                ChatRole::Assistant,
                vec![MessagePart::ToolUse(querymt::ToolCall {
                    id: "call-1".to_string(),
                    call_type: "function".to_string(),
                    function: querymt::FunctionCall {
                        name: "read".to_string(),
                        arguments: "{}".to_string(),
                    },
                })],
                11,
            ),
            stored_message(
                &sid,
                "steer-1",
                ChatRole::User,
                vec![MessagePart::Steering {
                    run_id: "run-1".to_string(),
                    client_input_id: Some("cid".to_string()),
                    blocks: text_blocks("steer"),
                }],
                12,
            ),
        ],
    )
    .await;

    let records = storage.get_user_prompts(&sid, None).await.unwrap();
    assert_eq!(records.len(), 2);
    assert_eq!(records[0].message_id, "prompt-1");
    assert_eq!(records[0].timestamp, 10);
    assert_eq!(records[0].blocks.len(), 2);
    assert!(matches!(records[0].blocks[1], ContentBlock::Image(_)));
    assert_eq!(records[1].message_id, "steer-1");
    assert_eq!(records[1].timestamp, 12);
    assert_eq!(records[1].message_order, 2);

    let history = storage.get_history(&sid).await.unwrap();
    assert_eq!(records, user_prompt_records(&history));
}

#[tokio::test]
async fn record_position_counts_every_message() {
    let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
    let sid = new_session_id(&storage).await;
    store_all(
        &storage,
        &sid,
        vec![
            prompt_message(&sid, "p1", "first", 1),
            assistant_message(&sid, "a1", 2),
            assistant_message(&sid, "a2", 3),
            assistant_message(&sid, "a3", 4),
            prompt_message(&sid, "p2", "second", 5),
        ],
    )
    .await;

    let records = storage.get_user_prompts(&sid, None).await.unwrap();
    let positions: Vec<(&str, u64)> = records
        .iter()
        .map(|r| (r.message_id.as_str(), r.message_order))
        .collect();
    assert_eq!(positions, [("p1", 0), ("p2", 4)]);
    let history = storage.get_history(&sid).await.unwrap();
    assert_eq!(records, user_prompt_records(&history));
}

#[tokio::test]
async fn requested_ids_select_their_records() {
    let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
    let sid = new_session_id(&storage).await;
    store_all(
        &storage,
        &sid,
        vec![
            prompt_message(&sid, "p1", "one", 1),
            assistant_message(&sid, "a1", 2),
            prompt_message(&sid, "p2", "two", 3),
            prompt_message(&sid, "p3", "three", 4),
        ],
    )
    .await;

    // Requested out of order, with an assistant id and an unknown id.
    let ids = vec![
        "p2".to_string(),
        "a1".to_string(),
        "missing".to_string(),
        "p1".to_string(),
    ];
    let records = storage.get_user_prompts(&sid, Some(&ids)).await.unwrap();
    let got: Vec<(&str, u64)> = records
        .iter()
        .map(|r| (r.message_id.as_str(), r.message_order))
        .collect();
    assert_eq!(got, [("p1", 0), ("p2", 2)]);
}

#[tokio::test]
async fn request_without_ids_returns_every_prompt() {
    let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
    let sid = new_session_id(&storage).await;
    let mut messages = Vec::new();
    for i in 0..5 {
        messages.push(prompt_message(&sid, &format!("p{i}"), "prompt", i * 2 + 1));
        messages.push(assistant_message(&sid, &format!("a{i}"), i * 2 + 2));
    }
    messages.push(stored_message(
        &sid,
        "steer",
        ChatRole::User,
        vec![MessagePart::Steering {
            run_id: "run".to_string(),
            client_input_id: None,
            blocks: text_blocks("steer"),
        }],
        100,
    ));
    store_all(&storage, &sid, messages).await;

    let records = storage.get_user_prompts(&sid, None).await.unwrap();
    assert_eq!(records.len(), 6);
    assert!(
        records
            .windows(2)
            .all(|w| w[0].message_order < w[1].message_order)
    );
    assert_eq!(records[5].message_id, "steer");
}

#[tokio::test]
async fn user_prompts_for_unknown_session_is_not_found() {
    let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
    let err = storage.get_user_prompts("nope", None).await.unwrap_err();
    assert!(matches!(
        err,
        querymt_agent_core::session::error::SessionError::SessionNotFound(_)
    ));
}

fn query_plan(conn: &Connection, sql: &str, param_count: usize) -> Vec<String> {
    let mut stmt = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
    let params: Vec<rusqlite::types::Value> = match param_count {
        1 => vec![rusqlite::types::Value::Integer(1)],
        _ => vec![
            rusqlite::types::Value::Integer(1),
            rusqlite::types::Value::Null,
        ],
    };
    stmt.query_map(rusqlite::params_from_iter(params), |row| {
        row.get::<_, String>(3)
    })
    .unwrap()
    .collect::<Result<_, _>>()
    .unwrap()
}

#[tokio::test]
async fn session_message_reads_use_indexes() {
    let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
    let conn = storage.conn_for_test();
    let conn = conn.lock();

    let prompt_plan = query_plan(&conn, USER_PROMPTS_SQL, 2);
    assert!(
        prompt_plan
            .iter()
            .any(|s| s.contains("idx_messages_session_order")),
        "prompt query must use the order index, plan: {prompt_plan:?}"
    );
    assert!(
        prompt_plan
            .iter()
            .any(|s| s.contains("idx_message_parts_prompt")),
        "prompt query must use the prompt part index, plan: {prompt_plan:?}"
    );

    let messages_plan = query_plan(&conn, HISTORY_MESSAGES_SQL, 1);
    assert!(
        messages_plan
            .iter()
            .any(|s| s.contains("idx_messages_session_order")),
        "history messages must use the order index, plan: {messages_plan:?}"
    );
    assert!(
        !messages_plan.iter().any(|s| s.contains("USE TEMP B-TREE")),
        "history messages must not sort, plan: {messages_plan:?}"
    );

    let parts_plan = query_plan(&conn, HISTORY_PARTS_SQL, 1);
    assert!(
        parts_plan
            .iter()
            .any(|s| s.contains("idx_message_parts_message")),
        "history parts must use the per-message index, plan: {parts_plan:?}"
    );
    assert!(
        !parts_plan.iter().any(|s| s.contains("USE TEMP B-TREE")),
        "history parts must not sort, plan: {parts_plan:?}"
    );
}

#[tokio::test]
async fn large_tool_output_does_not_slow_prompt_records() {
    let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
    let sid = new_session_id(&storage).await;
    // 980 tool results of about 51 KB (50 MB) and 20 prompts.
    let payload = "x".repeat(51_000);
    let mut prompt_ids = Vec::new();
    let mut messages = Vec::new();
    for i in 0..1000i64 {
        if i % 50 == 0 {
            let id = format!("prompt-{i}");
            messages.push(prompt_message(&sid, &id, "do the thing", i));
            prompt_ids.push(id);
        } else {
            messages.push(tool_result_message(
                &sid,
                &format!("tool-{i}"),
                payload.clone(),
                i,
            ));
        }
    }
    assert_eq!(prompt_ids.len(), 20);
    store_all(&storage, &sid, messages).await;

    let started = std::time::Instant::now();
    let records = storage
        .get_user_prompts(&sid, Some(&prompt_ids))
        .await
        .unwrap();
    let elapsed = started.elapsed();
    assert_eq!(records.len(), 20);
    assert!(
        elapsed < std::time::Duration::from_millis(250),
        "prompt records took {elapsed:?}"
    );
}

/// Timing of `get_history` and `get_user_prompts` on the fixture of
/// `large_tool_output_does_not_slow_prompt_records` (task 7.7). Prints the
/// median of five reads; gated because it measures, it does not assert.
#[tokio::test]
async fn history_timing_on_the_50_mib_fixture() {
    if std::env::var("QMT_RUN_HISTORY_TIMING").is_err() {
        eprintln!("skipped: set QMT_RUN_HISTORY_TIMING=1");
        return;
    }
    let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
    let sid = new_session_id(&storage).await;
    let payload = "x".repeat(51_000);
    let mut prompt_ids = Vec::new();
    let mut messages = Vec::new();
    for i in 0..1000i64 {
        if i % 50 == 0 {
            let id = format!("prompt-{i}");
            messages.push(prompt_message(&sid, &id, "do the thing", i));
            prompt_ids.push(id);
        } else {
            messages.push(tool_result_message(
                &sid,
                &format!("tool-{i}"),
                payload.clone(),
                i,
            ));
        }
    }
    store_all(&storage, &sid, messages).await;

    let mut history = Vec::new();
    let mut prompts = Vec::new();
    for _ in 0..5 {
        let started = std::time::Instant::now();
        let h = storage.get_history(&sid).await.unwrap();
        history.push(started.elapsed());
        assert_eq!(h.len(), 1000);
        let started = std::time::Instant::now();
        let p = storage
            .get_user_prompts(&sid, Some(&prompt_ids))
            .await
            .unwrap();
        prompts.push(started.elapsed());
        assert_eq!(p.len(), 20);
    }
    history.sort();
    prompts.sort();
    eprintln!(
        "TIMING get_history median {:?} (all {:?}); get_user_prompts median {:?}",
        history[2], history, prompts[2]
    );
}

#[tokio::test]
async fn corrupt_tool_result_does_not_fail_prompt_records() {
    let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
    let sid = new_session_id(&storage).await;
    store_all(
        &storage,
        &sid,
        vec![
            prompt_message(&sid, "p1", "one", 1),
            tool_result_message(&sid, "t1", "output".to_string(), 2),
            prompt_message(&sid, "p2", "two", 3),
        ],
    )
    .await;
    {
        let conn = storage.conn_for_test();
        let conn = conn.lock();
        let changed = conn
            .execute(
                "UPDATE message_parts SET content_json = '{not json' WHERE part_type = 'tool_result'",
                [],
            )
            .unwrap();
        assert_eq!(changed, 1);
    }

    // The full history cannot decode the row, the prompt read does not touch it.
    assert!(storage.get_history(&sid).await.is_err());
    let records = storage.get_user_prompts(&sid, None).await.unwrap();
    let ids: Vec<&str> = records.iter().map(|r| r.message_id.as_str()).collect();
    assert_eq!(ids, ["p1", "p2"]);
    assert_eq!(records[1].message_order, 2);
}

#[tokio::test]
async fn database_file_uses_read_cache() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sessions.db");
    let migrated = SqliteStorage::connect(path.clone()).await.unwrap();
    let reopened = SqliteStorage::connect_with_options(path, false)
        .await
        .unwrap();
    for (label, storage) in [("migrating", &migrated), ("without migrations", &reopened)] {
        let conn = storage.conn_for_test();
        let conn = conn.lock();
        let cache: i64 = conn
            .query_row("PRAGMA cache_size", [], |r| r.get(0))
            .unwrap();
        let mmap: i64 = conn
            .query_row("PRAGMA mmap_size", [], |r| r.get(0))
            .unwrap();
        assert_eq!(cache, -65536, "{label}: cache_size");
        assert_eq!(mmap, 268_435_456, "{label}: mmap_size");
    }
}

type SpanRecord = (String, HashMap<String, String>);

/// Captures span names and recorded fields for the telemetry tests.
#[derive(Default, Clone)]
struct CapturedSpans {
    spans: std::sync::Arc<std::sync::Mutex<Vec<SpanRecord>>>,
    ids: std::sync::Arc<std::sync::Mutex<HashMap<u64, usize>>>,
}

struct FieldCapture<'a>(&'a mut HashMap<String, String>);

impl tracing::field::Visit for FieldCapture<'_> {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        self.0
            .insert(field.name().to_string(), format!("{value:?}"));
    }
    fn record_u64(&mut self, field: &tracing::field::Field, value: u64) {
        self.0.insert(field.name().to_string(), value.to_string());
    }
}

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for CapturedSpans {
    fn on_new_span(
        &self,
        attrs: &tracing::span::Attributes<'_>,
        id: &tracing::span::Id,
        _ctx: tracing_subscriber::layer::Context<'_, S>,
    ) {
        let mut fields = HashMap::new();
        attrs.record(&mut FieldCapture(&mut fields));
        let mut spans = self.spans.lock().unwrap();
        spans.push((attrs.metadata().name().to_string(), fields));
        self.ids
            .lock()
            .unwrap()
            .insert(id.into_u64(), spans.len() - 1);
    }

    fn on_record(
        &self,
        id: &tracing::span::Id,
        values: &tracing::span::Record<'_>,
        _ctx: tracing_subscriber::layer::Context<'_, S>,
    ) {
        if let Some(index) = self.ids.lock().unwrap().get(&id.into_u64()).copied() {
            let mut spans = self.spans.lock().unwrap();
            values.record(&mut FieldCapture(&mut spans[index].1));
        }
    }
}

fn capture_spans() -> (CapturedSpans, tracing::subscriber::DefaultGuard) {
    use tracing_subscriber::layer::SubscriberExt;
    let captured = CapturedSpans::default();
    let subscriber = tracing_subscriber::registry().with(captured.clone());
    (captured, tracing::subscriber::set_default(subscriber))
}

fn span_fields(captured: &CapturedSpans, name: &str) -> HashMap<String, String> {
    let spans = captured.spans.lock().unwrap();
    let matching: Vec<_> = spans.iter().filter(|(n, _)| n == name).collect();
    assert_eq!(matching.len(), 1, "expected one {name} span: {spans:?}");
    matching[0].1.clone()
}

#[tokio::test]
async fn prompt_record_read_emits_a_span() {
    let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
    let sid = new_session_id(&storage).await;
    let prompts: Vec<AgentMessage> = (0..3)
        .map(|i| prompt_message(&sid, &format!("p{i}"), &format!("prompt number {i}"), i))
        .collect();
    let expected_bytes: usize = prompts
        .iter()
        .map(|m| serde_json::to_string(&m.parts[0]).unwrap().len())
        .sum();
    store_all(&storage, &sid, prompts).await;

    let (captured, _guard) = capture_spans();
    storage.get_user_prompts(&sid, None).await.unwrap();

    let fields = span_fields(&captured, "session_store.get_user_prompts");
    assert_eq!(fields["session.id"], sid);
    assert_eq!(fields["rows"], "3");
    assert_eq!(fields["bytes"], expected_bytes.to_string());
}

#[tokio::test]
async fn full_history_read_emits_a_span() {
    let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
    let sid = new_session_id(&storage).await;
    let mut messages = Vec::new();
    for i in 0..5i64 {
        messages.push(stored_message(
            &sid,
            &format!("m{i}"),
            ChatRole::Assistant,
            vec![
                MessagePart::Text {
                    content: format!("first {i}"),
                },
                MessagePart::Text {
                    content: format!("second part {i}"),
                },
            ],
            i,
        ));
    }
    let expected_bytes: usize = messages
        .iter()
        .flat_map(|m| m.parts.iter())
        .map(|p| serde_json::to_string(p).unwrap().len())
        .sum();
    store_all(&storage, &sid, messages).await;

    let (captured, _guard) = capture_spans();
    storage.get_history(&sid).await.unwrap();

    let fields = span_fields(&captured, "session_store.get_history");
    assert_eq!(fields["session.id"], sid);
    assert_eq!(fields["rows"], "10");
    assert_eq!(fields["bytes"], expected_bytes.to_string());
}

#[tokio::test]
async fn fork_copies_events_that_point_at_the_forks_own_messages() {
    let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
    let sid = new_session_id(&storage).await;
    store_all(
        &storage,
        &sid,
        vec![
            prompt_message(&sid, "p1", "one", 1),
            assistant_message(&sid, "a1", 2),
            prompt_message(&sid, "p2", "two", 3),
        ],
    )
    .await;
    let prompt_event = |id: &str, text: &str| {
        new_durable(
            &sid,
            AgentEventKind::PromptReceived {
                slash_command: None,
                content: text.to_string(),
                message_id: Some(id.to_string()),
            },
        )
    };
    for event in [
        prompt_event("p1", "one"),
        new_durable(
            &sid,
            AgentEventKind::AssistantMessageStored {
                content: "reply a1".to_string(),
                thinking: None,
                reasoning_parts: Vec::new(),
                message_id: Some("a1".to_string()),
            },
        ),
        // After the fork point: must not be copied.
        prompt_event("p2", "two"),
    ] {
        storage.append_durable(&event).await.unwrap();
    }

    let fork_id = storage
        .fork_session(&sid, "a1", ForkOrigin::User)
        .await
        .unwrap();

    let fork_history = storage.get_history(&fork_id).await.unwrap();
    let fork_ids: Vec<String> = fork_history.iter().map(|m| m.id.clone()).collect();
    assert_eq!(fork_ids.len(), 2);
    assert!(!fork_ids.contains(&"p1".to_string()), "copies get new ids");

    let events = storage
        .load_session_stream(&fork_id, None, None)
        .await
        .unwrap();
    let event_message_ids: Vec<(&str, String)> = events
        .iter()
        .filter_map(|e| match &e.kind {
            AgentEventKind::PromptReceived {
                message_id: Some(id),
                ..
            } => Some(("prompt", id.clone())),
            AgentEventKind::AssistantMessageStored {
                message_id: Some(id),
                ..
            } => Some(("assistant", id.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(
        event_message_ids,
        [
            ("prompt", fork_ids[0].clone()),
            ("assistant", fork_ids[1].clone())
        ],
        "copied events reference the fork's own messages, in order"
    );

    // The prompt record is selectable through the copied event's id.
    let prompt_event_id = event_message_ids[0].1.clone();
    let records = storage
        .get_user_prompts(&fork_id, Some(std::slice::from_ref(&prompt_event_id)))
        .await
        .unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].message_id, prompt_event_id);
    assert_eq!(records[0].blocks.len(), 1);

    // The source session's events are untouched.
    let source_events = storage.load_session_stream(&sid, None, None).await.unwrap();
    assert!(source_events.iter().any(|e| matches!(
        &e.kind,
        AgentEventKind::PromptReceived { message_id: Some(id), .. } if id == "p1"
    )));
}

#[tokio::test]
async fn prompt_row_decoding_to_another_part_is_skipped_but_counted() {
    let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
    let sid = new_session_id(&storage).await;
    store_all(
        &storage,
        &sid,
        vec![
            prompt_message(&sid, "p1", "one", 1),
            prompt_message(&sid, "p2", "two", 2),
        ],
    )
    .await;
    // `part_type` still says prompt, but the JSON is a text part.
    let mismatched = serde_json::to_string(&MessagePart::Text {
        content: "not a prompt".to_string(),
    })
    .unwrap();
    {
        let conn = storage.conn_for_test();
        let conn = conn.lock();
        let changed = conn
            .execute(
                "UPDATE message_parts SET content_json = ?1
                 WHERE message_id = (SELECT id FROM messages WHERE public_id = 'p2')",
                [&mismatched],
            )
            .unwrap();
        assert_eq!(changed, 1);
    }
    let intact = serde_json::to_string(&MessagePart::Prompt {
        blocks: text_blocks("one"),
    })
    .unwrap();

    let (captured, _guard) = capture_spans();
    let records = storage.get_user_prompts(&sid, None).await.unwrap();

    let ids: Vec<&str> = records.iter().map(|r| r.message_id.as_str()).collect();
    assert_eq!(ids, ["p1"]);
    // rows and bytes both cover every row read, including the skipped one.
    let fields = span_fields(&captured, "session_store.get_user_prompts");
    assert_eq!(fields["rows"], "2");
    assert_eq!(
        fields["bytes"],
        (intact.len() + mismatched.len()).to_string()
    );
}

// ══════════════════════════════════════════════════════════════════════
// Persisted todo plans (session_todo_plans)
// ══════════════════════════════════════════════════════════════════════

fn todowrite_kind(todos: &str) -> AgentEventKind {
    AgentEventKind::ToolCallStart {
        tool_call_id: "call".into(),
        tool_name: "todowrite".into(),
        arguments: format!(r#"{{"todos":{todos}}}"#),
    }
}

fn stored_plan(conn: &Connection, public_id: &str) -> Option<serde_json::Value> {
    conn.query_row(
        "SELECT p.entries_json FROM session_todo_plans p \
         JOIN sessions s ON s.id = p.session_id WHERE s.public_id = ?1",
        [public_id],
        |row| row.get::<_, String>(0),
    )
    .ok()
    .map(|json| serde_json::from_str(&json).unwrap())
}

fn stored_contents(conn: &Connection, public_id: &str) -> Option<Vec<String>> {
    stored_plan(conn, public_id).map(|plan| {
        plan.as_array()
            .unwrap()
            .iter()
            .map(|entry| entry["content"].as_str().unwrap().to_owned())
            .collect()
    })
}

async fn storage_with_session() -> (SqliteStorage, String) {
    let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
    let session = storage
        .create_session(Some("todos".into()), None, None, None)
        .await
        .unwrap();
    (storage, session.public_id)
}

/// A database that has applied every migration except 0041, with the table
/// `init_schema` created for fresh installs removed again.
fn legacy_db_without_todo_plans() -> Connection {
    let mut conn = Connection::open_in_memory().unwrap();
    conn.execute("PRAGMA foreign_keys = ON;", []).unwrap();
    conn.execute_batch(
        "CREATE TABLE schema_migrations (
             version TEXT PRIMARY KEY,
             applied_at INTEGER NOT NULL
         );",
    )
    .unwrap();
    // Only the steps before the journal rebuild: the raw SQL below writes the
    // old journal shape.
    for migration in MIGRATIONS
        .iter()
        .take_while(|m| m.version != "0043_remove_deleted_session_leftovers")
        .filter(|m| m.version != "0041_session_todo_plans")
    {
        migration.apply_raw(&mut conn).unwrap();
        conn.execute(
            "INSERT INTO schema_migrations (version, applied_at) VALUES (?1, 0)",
            [migration.version],
        )
        .unwrap();
    }
    conn.execute_batch("DROP TABLE IF EXISTS session_todo_plans;")
        .unwrap();
    conn
}

fn insert_legacy_session(conn: &Connection, public_id: &str) {
    conn.execute(
        "INSERT INTO sessions (public_id, created_at, updated_at) \
         VALUES (?1, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
        [public_id],
    )
    .unwrap();
}

fn insert_legacy_event(conn: &Connection, session: &str, seq: i64, kind: &AgentEventKind) {
    conn.execute(
        "INSERT INTO event_journal \
         (event_id, stream_seq, session_id, timestamp, origin, kind, payload_json) \
         VALUES (?1, ?2, ?3, 0, 'local', ?4, ?5)",
        rusqlite::params![
            format!("evt-{seq}"),
            seq,
            session,
            kind.tag(),
            serde_json::to_string(kind).unwrap()
        ],
    )
    .unwrap();
}

#[test]
fn todo_plan_migration_is_empty_on_a_fresh_install() {
    let mut conn = Connection::open_in_memory().unwrap();
    conn.execute("PRAGMA foreign_keys = ON;", []).unwrap();
    apply_migrations(&mut conn).expect("fresh install");
    let rows: i64 = conn
        .query_row("SELECT COUNT(*) FROM session_todo_plans", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rows, 0);
}

#[test]
fn todo_plan_migration_backfills_the_last_todowrite_of_each_session() {
    let mut conn = legacy_db_without_todo_plans();
    for id in ["with-todos", "emptied", "no-todos", "malformed-last"] {
        insert_legacy_session(&conn, id);
    }
    // The last todowrite decides.
    insert_legacy_event(
        &conn,
        "with-todos",
        1,
        &todowrite_kind(r#"[{"content":"old","status":"pending"}]"#),
    );
    insert_legacy_event(
        &conn,
        "with-todos",
        2,
        &todowrite_kind(
            r#"[{"content":"done","status":"completed"},{"content":"next","status":"pending"},{"content":"dropped","status":"cancelled"}]"#,
        ),
    );
    // A last todowrite with an empty list leaves no row.
    insert_legacy_event(
        &conn,
        "emptied",
        3,
        &todowrite_kind(r#"[{"content":"gone","status":"pending"}]"#),
    );
    insert_legacy_event(&conn, "emptied", 4, &todowrite_kind("[]"));
    // Other tools and other sessions' events are ignored.
    insert_legacy_event(
        &conn,
        "no-todos",
        5,
        &AgentEventKind::ToolCallStart {
            tool_call_id: "c".into(),
            tool_name: "shell".into(),
            arguments: r#"{"todos":[{"content":"x","status":"pending"}]}"#.into(),
        },
    );
    // Arguments that are not a todo list do not replace the plan.
    insert_legacy_event(
        &conn,
        "malformed-last",
        6,
        &todowrite_kind(r#"[{"content":"kept","status":"in_progress"}]"#),
    );
    insert_legacy_event(
        &conn,
        "malformed-last",
        7,
        &AgentEventKind::ToolCallStart {
            tool_call_id: "c".into(),
            tool_name: "todowrite".into(),
            arguments: r#"{"nope":1}"#.into(),
        },
    );

    apply_migrations(&mut conn).expect("apply 0041");

    assert_eq!(
        stored_contents(&conn, "with-todos"),
        Some(vec!["done".to_owned(), "next".to_owned()])
    );
    assert_eq!(stored_contents(&conn, "emptied"), None);
    assert_eq!(stored_contents(&conn, "no-todos"), None);
    assert_eq!(
        stored_contents(&conn, "malformed-last"),
        Some(vec!["kept".to_owned()])
    );
}

#[tokio::test]
async fn journaled_todowrite_upserts_replaces_and_empties_the_plan() {
    let (storage, session) = storage_with_session().await;
    let journal: &dyn EventJournal = &storage;
    let conn = storage.conn_for_test();

    journal
        .append_durable(&new_durable(
            &session,
            todowrite_kind(
                r#"[{"content":"a","status":"completed"},{"content":"b","status":"pending"}]"#,
            ),
        ))
        .await
        .unwrap();
    assert_eq!(
        stored_contents(&conn.lock(), &session),
        Some(vec!["a".into(), "b".into()])
    );

    journal
        .append_durable(&new_durable(
            &session,
            todowrite_kind(r#"[{"content":"c","status":"in_progress"}]"#),
        ))
        .await
        .unwrap();
    let plan = stored_plan(&conn.lock(), &session).unwrap();
    assert_eq!(plan.as_array().unwrap().len(), 1);
    assert_eq!(plan[0]["content"], "c");
    assert_eq!(plan[0]["status"], "in_progress");

    journal
        .append_durable(&new_durable(&session, todowrite_kind("[]")))
        .await
        .unwrap();
    assert_eq!(stored_plan(&conn.lock(), &session), None);
}

#[tokio::test]
async fn malformed_or_foreign_todowrite_leaves_the_plan_unchanged() {
    let (storage, session) = storage_with_session().await;
    let journal: &dyn EventJournal = &storage;
    let conn = storage.conn_for_test();
    journal
        .append_durable(&new_durable(
            &session,
            todowrite_kind(r#"[{"content":"a","status":"pending"}]"#),
        ))
        .await
        .unwrap();

    for (tool_name, arguments) in [
        ("todowrite", r#"{"nothing":true}"#),
        ("todowrite", "not json"),
        ("todowrite", r#"{"todos":"nope"}"#),
        ("shell", r#"{"todos":[]}"#),
    ] {
        journal
            .append_durable(&new_durable(
                &session,
                AgentEventKind::ToolCallStart {
                    tool_call_id: "c".into(),
                    tool_name: tool_name.into(),
                    arguments: arguments.into(),
                },
            ))
            .await
            .unwrap();
        assert_eq!(
            stored_contents(&conn.lock(), &session),
            Some(vec!["a".into()]),
            "{tool_name} {arguments}"
        );
    }
}

#[tokio::test]
async fn batch_and_source_appends_project_todowrite_into_the_plan() {
    let (storage, session) = storage_with_session().await;
    let journal: &dyn EventJournal = &storage;
    let conn = storage.conn_for_test();

    let results = journal
        .append_durable_batch(&[
            new_durable(
                &session,
                todowrite_kind(r#"[{"content":"first","status":"pending"}]"#),
            ),
            new_durable(&session, AgentEventKind::Cancelled),
            new_durable(
                &session,
                todowrite_kind(r#"[{"content":"second","status":"pending"}]"#),
            ),
        ])
        .await;
    assert!(results.iter().all(Result::is_ok));
    assert_eq!(
        stored_contents(&conn.lock(), &session),
        Some(vec!["second".into()])
    );

    journal
        .append_durable_from_source(&NewDurableEvent {
            origin: EventOrigin::Remote,
            source_node: Some("peer".to_string()),
            source_node_id: Some("node-a".to_string()),
            source_seq: Some(1),
            ..new_durable(
                &session,
                todowrite_kind(r#"[{"content":"remote","status":"pending"}]"#),
            )
        })
        .await
        .unwrap();
    assert_eq!(
        stored_contents(&conn.lock(), &session),
        Some(vec!["remote".into()])
    );
}

#[tokio::test]
async fn batch_fallback_appends_each_event_atomically_with_its_plan() {
    let (storage, session) = storage_with_session().await;
    let journal: &dyn EventJournal = &storage;
    let conn = storage.conn_for_test();

    let remote = |content: &str| NewDurableEvent {
        origin: EventOrigin::Remote,
        source_node: Some("peer".to_string()),
        source_node_id: Some("node-a".to_string()),
        source_seq: Some(1),
        ..new_durable(
            &session,
            todowrite_kind(&format!(
                r#"[{{"content":"{content}","status":"pending"}}]"#
            )),
        )
    };

    // The duplicate source identity fails the batch, so every event is
    // retried on its own.
    let results = journal
        .append_durable_batch(&[
            new_durable(
                &session,
                todowrite_kind(r#"[{"content":"local","status":"pending"}]"#),
            ),
            remote("first-remote"),
            remote("duplicate-remote"),
        ])
        .await;
    assert!(results[0].is_ok());
    let second = results[1].as_ref().expect("first remote append succeeds");
    assert!(results[2].is_err(), "the duplicate is rejected");

    // The rejected duplicate neither moved the plan nor consumed a sequence.
    assert_eq!(
        stored_contents(&conn.lock(), &session),
        Some(vec!["first-remote".into()])
    );
    let next = journal
        .append_durable(&new_durable(&session, AgentEventKind::Cancelled))
        .await
        .unwrap();
    assert_eq!(next.stream_seq, second.stream_seq + 1);
}

#[tokio::test]
async fn batch_stops_when_sqlite_rolls_back_the_whole_transaction() {
    let (storage, session) = storage_with_session().await;
    let journal: &dyn EventJournal = &storage;
    let conn = storage.conn_for_test();
    let count = |conn: &rusqlite::Connection| -> i64 {
        conn.query_row("SELECT COUNT(*) FROM event_journal", [], |r| r.get(0))
            .unwrap()
    };
    let before = count(&conn.lock());
    // The second insert of the batch rolls back the whole transaction, as
    // disk-full or I/O errors can. The third would then fit again.
    conn.lock()
        .execute_batch(&format!(
            "CREATE TRIGGER test_rollback_batch BEFORE INSERT ON event_journal \
             WHEN (SELECT COUNT(*) FROM event_journal) > {before} \
             BEGIN SELECT RAISE(ROLLBACK, 'test rollback'); END;"
        ))
        .unwrap();

    let results = journal
        .append_durable_batch(&[
            new_durable(&session, AgentEventKind::Cancelled),
            new_durable(&session, AgentEventKind::Cancelled),
            new_durable(&session, AgentEventKind::Cancelled),
        ])
        .await;

    assert_eq!(results.len(), 3);
    assert!(
        results.iter().all(Result::is_err),
        "nothing of a rolled-back batch is reported stored: {results:?}"
    );
    assert_eq!(
        count(&conn.lock()),
        before,
        "no event of the batch commits on its own after the rollback"
    );
}

#[tokio::test]
async fn view_store_reports_the_current_plans_of_the_asked_sessions_only() {
    let (storage, with_plan) = storage_with_session().await;
    let emptied = storage
        .create_session(Some("emptied".into()), None, None, None)
        .await
        .unwrap()
        .public_id;
    let never = storage
        .create_session(Some("never".into()), None, None, None)
        .await
        .unwrap()
        .public_id;
    let other = storage
        .create_session(Some("other".into()), None, None, None)
        .await
        .unwrap()
        .public_id;
    let journal: &dyn EventJournal = &storage;
    for (session, todos) in [
        (&with_plan, r#"[{"content":"a","status":"pending"}]"#),
        (&emptied, r#"[{"content":"a","status":"pending"}]"#),
        (&emptied, "[]"),
        (&other, r#"[{"content":"z","status":"pending"}]"#),
    ] {
        journal
            .append_durable(&new_durable(session, todowrite_kind(todos)))
            .await
            .unwrap();
    }

    let view_store: &dyn ViewStore = &storage;
    let ask = vec![with_plan.clone(), emptied, never, "unknown".to_string()];
    let plans = view_store.get_session_todo_plans(&ask).await.unwrap();
    assert_eq!(plans.len(), 1, "{plans:?}");
    assert_eq!(plans[&with_plan][0].content, "a");

    assert!(
        view_store
            .get_session_todo_plans(&[])
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn todowrite_for_an_unknown_session_is_journaled_without_a_plan_row() {
    let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
    let journal: &dyn EventJournal = &storage;
    journal
        .append_durable(&new_durable(
            "no-such-session",
            todowrite_kind(r#"[{"content":"a","status":"pending"}]"#),
        ))
        .await
        .expect("the event is still journaled");
    let rows: i64 = storage
        .conn_for_test()
        .lock()
        .query_row("SELECT COUNT(*) FROM session_todo_plans", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rows, 0);
}

#[tokio::test]
async fn rewinding_past_the_last_todowrite_restores_the_previous_plan() {
    let (storage, session) = storage_with_session().await;
    let journal: &dyn EventJournal = &storage;
    let conn = storage.conn_for_test();

    journal
        .append_durable(&new_durable(
            &session,
            todowrite_kind(r#"[{"content":"first","status":"pending"}]"#),
        ))
        .await
        .unwrap();
    let second = journal
        .append_durable(&new_durable(
            &session,
            todowrite_kind(r#"[{"content":"second","status":"pending"}]"#),
        ))
        .await
        .unwrap();
    assert_eq!(
        stored_contents(&conn.lock(), &session),
        Some(vec!["second".into()])
    );

    journal
        .delete_session_events_range(&session, second.stream_seq, None)
        .await
        .unwrap();
    assert_eq!(
        stored_contents(&conn.lock(), &session),
        Some(vec!["first".into()])
    );
}

#[tokio::test]
async fn rewinding_past_every_todowrite_removes_the_plan() {
    let (storage, session) = storage_with_session().await;
    let journal: &dyn EventJournal = &storage;
    let conn = storage.conn_for_test();

    let first = journal
        .append_durable(&new_durable(
            &session,
            todowrite_kind(r#"[{"content":"only","status":"pending"}]"#),
        ))
        .await
        .unwrap();
    assert!(stored_plan(&conn.lock(), &session).is_some());

    journal
        .delete_session_events_range(&session, first.stream_seq, None)
        .await
        .unwrap();
    assert_eq!(stored_plan(&conn.lock(), &session), None);
}

/// Undo does not revert the model selection, so a rewind keeps the
/// `provider_changed` rows and deletes the conversation events around them.
#[tokio::test]
async fn rewind_keeps_provider_changed() {
    let (storage, session) = storage_with_session().await;
    let journal: &dyn EventJournal = &storage;
    let selection = |model: &str, limit: u64| AgentEventKind::ProviderChanged {
        provider: "p".into(),
        model: model.into(),
        config_id: 1,
        context_limit: Some(limit),
        provider_node_id: None,
        model_id: None,
        compact_at: None,
    };

    let first = journal
        .append_durable(&new_durable(&session, AgentEventKind::Cancelled))
        .await
        .unwrap();
    journal
        .append_durable(&new_durable(&session, selection("x", 24_576)))
        .await
        .unwrap();
    journal
        .append_durable(&new_durable(&session, AgentEventKind::Cancelled))
        .await
        .unwrap();
    journal
        .append_durable(&new_durable(&session, selection("y", 131_072)))
        .await
        .unwrap();
    journal
        .append_durable(&new_durable(&session, AgentEventKind::Cancelled))
        .await
        .unwrap();

    let deleted = journal
        .delete_session_events_range(&session, first.stream_seq, None)
        .await
        .unwrap();
    assert_eq!(deleted, 3, "only the three conversation events are deleted");

    let kept = journal
        .load_session_stream(&session, None, None)
        .await
        .unwrap();
    let limits: Vec<_> = kept
        .into_iter()
        .map(querymt_agent_core::events::AgentEvent::from)
        .map(|event| match event.kind {
            AgentEventKind::ProviderChanged { context_limit, .. } => context_limit,
            other => panic!("unexpected survivor {other:?}"),
        })
        .collect();
    assert_eq!(limits, [Some(24_576), Some(131_072)]);
    let last = journal.last_provider_changed(&session).await.unwrap();
    assert!(matches!(
        last.map(|event| event.kind),
        Some(AgentEventKind::ProviderChanged {
            context_limit: Some(131_072),
            ..
        })
    ));
}

#[tokio::test]
async fn deleting_a_session_removes_its_todo_plan() {
    let (storage, session) = storage_with_session().await;
    let journal: &dyn EventJournal = &storage;
    let conn = storage.conn_for_test();
    journal
        .append_durable(&new_durable(
            &session,
            todowrite_kind(r#"[{"content":"a","status":"pending"}]"#),
        ))
        .await
        .unwrap();
    assert!(stored_plan(&conn.lock(), &session).is_some());

    let store: &dyn SessionStore = &storage;
    store.delete_session(&session).await.unwrap();
    let rows: i64 = conn
        .lock()
        .query_row("SELECT COUNT(*) FROM session_todo_plans", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rows, 0, "session deletion cascades the plan");

    let recreated = storage
        .create_session(Some("again".into()), None, None, None)
        .await
        .unwrap();
    assert_eq!(stored_plan(&conn.lock(), &recreated.public_id), None);
}

#[tokio::test]
async fn every_session_listing_carries_the_todo_plan() {
    let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
    let root = storage
        .create_session(Some("root".into()), Some("/workspace".into()), None, None)
        .await
        .unwrap();
    let fork = storage
        .create_session(
            Some("fork".into()),
            Some("/workspace".into()),
            Some(root.public_id.clone()),
            Some(ForkOrigin::User),
        )
        .await
        .unwrap();
    let bare = storage
        .create_session(Some("bare".into()), Some("/workspace".into()), None, None)
        .await
        .unwrap();
    let journal: &dyn EventJournal = &storage;
    for (session, todos) in [
        (
            &root.public_id,
            r#"[{"content":"done","status":"completed"},{"content":"next","status":"pending"}]"#,
        ),
        (
            &fork.public_id,
            r#"[{"content":"fork step","status":"in_progress","priority":"high"}]"#,
        ),
    ] {
        journal
            .append_durable(&new_durable(session, todowrite_kind(todos)))
            .await
            .unwrap();
    }
    let view: &dyn ViewStore = &storage;
    let store: &dyn SessionStore = &storage;
    store
        .set_session_pinned(&root.public_id, true)
        .await
        .unwrap();

    type Plan = Option<Vec<String>>;
    fn plan_of(
        items: impl IntoIterator<Item = querymt_agent_core::session::projection::SessionListItem>,
        id: &str,
    ) -> Plan {
        items
            .into_iter()
            .find(|item| item.session_id == id)
            .unwrap_or_else(|| panic!("{id} is listed"))
            .todo_plan
            .map(|entries| {
                entries
                    .into_iter()
                    .map(|entry| format!("{}:{:?}", entry.content, entry.status))
                    .collect()
            })
    }
    let root_plan: Plan = Some(vec!["done:Completed".into(), "next:Pending".into()]);
    let fork_plan: Plan = Some(vec!["fork step:InProgress".into()]);

    // Flat view with filter (raw-row path).
    let flat = view.get_session_list_view(None).await.unwrap();
    let flat: Vec<_> = flat.groups.into_iter().flat_map(|g| g.sessions).collect();
    assert_eq!(plan_of(flat.clone(), &root.public_id), root_plan);
    assert_eq!(plan_of(flat.clone(), &fork.public_id), fork_plan);
    assert_eq!(plan_of(flat, &bare.public_id), None);

    // Grouped browse.
    let (groups, _, _) = view
        .browse_session_groups(None, 20, 20, SessionScope::All)
        .await
        .unwrap();
    let grouped: Vec<_> = groups.into_iter().flat_map(|g| g.sessions).collect();
    assert_eq!(plan_of(grouped.clone(), &root.public_id), root_plan);
    assert_eq!(plan_of(grouped.clone(), &fork.public_id), fork_plan);
    assert_eq!(plan_of(grouped, &bare.public_id), None);

    // One group, cwd-filtered.
    let (group, _) = view
        .list_group_sessions(Some("/workspace".into()), None, 20, SessionScope::All)
        .await
        .unwrap();
    assert_eq!(plan_of(group.sessions.clone(), &root.public_id), root_plan);
    assert_eq!(plan_of(group.sessions, &bare.public_id), None);

    // Paged flat items, with and without the cwd filter.
    for cwd in [None, Some("/workspace".to_string())] {
        let (items, _, _) = view
            .list_session_items(cwd, None, 20, SessionScope::All)
            .await
            .unwrap();
        assert_eq!(plan_of(items.clone(), &root.public_id), root_plan);
        assert_eq!(plan_of(items, &bare.public_id), None);
    }

    // Children of the root.
    let (children, _) = view
        .list_session_children(root.public_id.clone(), None, 20)
        .await
        .unwrap();
    assert_eq!(plan_of(children.sessions, &fork.public_id), fork_plan);

    // Pinned listing.
    let (pinned, _, _) = view
        .list_session_items_with_pins(
            None,
            None,
            20,
            SessionScope::All,
            SessionLifecycleFilter::default(),
            Some(true),
        )
        .await
        .unwrap();
    assert_eq!(pinned.len(), 1);
    assert_eq!(plan_of(pinned, &root.public_id), root_plan);
}

/// Migration runner: atomic steps, concurrent opens and re-runnable legacy
/// steps (`session-database-upgrade`).
mod migration_runner {
    use super::*;
    use crate::session::sqlite_storage::migrations::{
        Migration, MigrationFn, apply_migration_list,
    };
    use rusqlite::Transaction;
    use std::sync::atomic::{AtomicBool, Ordering};

    fn create_t_a(tx: &Transaction) -> rusqlite::Result<()> {
        tx.execute_batch("CREATE TABLE t_a (x INTEGER);")
    }

    fn create_t_b_then_fail(tx: &Transaction) -> rusqlite::Result<()> {
        tx.execute_batch("CREATE TABLE t_b (x INTEGER);")?;
        Err(rusqlite::Error::InvalidQuery)
    }

    static FAIL_ONCE: AtomicBool = AtomicBool::new(true);

    fn create_t_b_failing_once(tx: &Transaction) -> rusqlite::Result<()> {
        tx.execute_batch("CREATE TABLE t_b (x INTEGER);")?;
        if FAIL_ONCE.swap(false, Ordering::SeqCst) {
            return Err(rusqlite::Error::InvalidQuery);
        }
        Ok(())
    }

    const FAILING_LIST: &[Migration] = &[
        Migration {
            version: "9001_create_a",
            apply: MigrationFn::Atomic(create_t_a),
        },
        Migration {
            version: "9002_create_b_then_fail",
            apply: MigrationFn::Atomic(create_t_b_then_fail),
        },
    ];

    const FAILING_ONCE_LIST: &[Migration] = &[
        Migration {
            version: "9001_create_a",
            apply: MigrationFn::Atomic(create_t_a),
        },
        Migration {
            version: "9002_create_b_failing_once",
            apply: MigrationFn::Atomic(create_t_b_failing_once),
        },
    ];

    fn table_exists(conn: &Connection, name: &str) -> bool {
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
            [name],
            |row| row.get(0),
        )
        .unwrap()
    }

    fn recorded(conn: &Connection, version: &str) -> bool {
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM schema_migrations WHERE version = ?1)",
            [version],
            |row| row.get(0),
        )
        .unwrap()
    }

    #[test]
    fn step_that_fails_partway_leaves_no_trace() {
        let mut conn = Connection::open_in_memory().unwrap();
        let err = apply_migration_list(&mut conn, FAILING_LIST);
        assert!(err.is_err(), "the failing step must fail the upgrade");
        assert!(table_exists(&conn, "t_a"), "the earlier step is kept");
        assert!(recorded(&conn, "9001_create_a"));
        assert!(
            !table_exists(&conn, "t_b"),
            "the table the failing step created must be rolled back"
        );
        assert!(!recorded(&conn, "9002_create_b_then_fail"));
    }

    #[test]
    fn interrupted_upgrade_completes_on_the_next_open() {
        FAIL_ONCE.store(true, Ordering::SeqCst);
        let file = tempfile::NamedTempFile::new().unwrap();
        {
            let mut conn = Connection::open(file.path()).unwrap();
            assert!(apply_migration_list(&mut conn, FAILING_ONCE_LIST).is_err());
        }
        let mut conn = Connection::open(file.path()).unwrap();
        apply_migration_list(&mut conn, FAILING_ONCE_LIST).expect("next open completes");
        assert!(table_exists(&conn, "t_a"));
        assert!(table_exists(&conn, "t_b"));
        assert!(recorded(&conn, "9002_create_b_failing_once"));
    }

    /// Released databases record `0046` without `0045` (design Migration
    /// Plan): a step is applied when its own version is missing, whatever
    /// higher versions are recorded.
    #[test]
    fn missing_lower_version_is_applied_after_a_higher_one() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE schema_migrations (
                 version TEXT PRIMARY KEY,
                 applied_at INTEGER NOT NULL
             );
             INSERT INTO schema_migrations (version, applied_at) VALUES ('9002_create_b', 0);",
        )
        .unwrap();
        const LIST: &[Migration] = &[
            Migration {
                version: "9001_create_a",
                apply: MigrationFn::Atomic(create_t_a),
            },
            Migration {
                version: "9002_create_b",
                apply: MigrationFn::Atomic(create_t_b_then_fail),
            },
        ];
        apply_migration_list(&mut conn, LIST).expect("the recorded step is skipped");
        assert!(table_exists(&conn, "t_a"), "the missing lower step runs");
        assert!(recorded(&conn, "9001_create_a"));
        assert!(
            !table_exists(&conn, "t_b"),
            "the recorded step does not run"
        );
    }

    /// Writes a database file in the shape of the `0001` baseline, in WAL mode.
    fn seed_baseline_file(path: &std::path::Path) {
        let conn = Connection::open(path).unwrap();
        conn.query_row("PRAGMA journal_mode=WAL", [], |r| r.get::<_, String>(0))
            .unwrap();
        conn.execute_batch(LEGACY_BASELINE_SCHEMA).unwrap();
        conn.execute_batch(
            "CREATE TABLE schema_migrations (
                 version TEXT PRIMARY KEY,
                 applied_at INTEGER NOT NULL
             );
             INSERT INTO schema_migrations (version, applied_at) VALUES ('0001_initial_reset', 0);",
        )
        .unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn two_opens_race_on_an_old_database() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("old.db");
        seed_baseline_file(&path);

        let (a, b) = tokio::join!(
            SqliteStorage::connect(path.clone()),
            SqliteStorage::connect(path.clone())
        );
        let a = a.expect("first open succeeds");
        let b = b.expect("second open succeeds");

        let conn = Connection::open(&path).unwrap();
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM schema_migrations", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, MIGRATIONS.len() as i64);

        // Both handles read and write sessions, and the search index is the
        // current one: a step re-run by the slower open (such as `0009`
        // restoring the legacy index) would leave renames unsearchable.
        use querymt_agent_core::session::projection::{SessionScope, ViewStore};
        async fn found(storage: &SqliteStorage, term: &str) -> Vec<String> {
            let view: &dyn ViewStore = storage;
            let (groups, _, _) = view
                .search_sessions(term.to_string(), None, 50, SessionScope::All)
                .await
                .unwrap();
            groups
                .into_iter()
                .flat_map(|g| g.sessions)
                .map(|s| s.session_id)
                .collect()
        }
        for (writer, reader, old, new) in [
            (&a, &b, "zebrafish", "quokka"),
            (&b, &a, "wombat", "axolotl"),
        ] {
            let id = writer
                .create_session(Some(old.into()), None, None, None)
                .await
                .unwrap()
                .public_id;
            writer
                .set_session_name(&id, Some(new.into()))
                .await
                .unwrap();
            assert_eq!(found(reader, new).await, vec![id.clone()], "{new}");
            assert!(found(reader, old).await.is_empty(), "{old}");
        }
    }

    #[tokio::test]
    async fn open_without_migrations_refuses_a_journal_before_the_rekey() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("old.db");
        seed_baseline_file(&path);
        let before = std::fs::read(&path).unwrap();

        let Err(err) = SqliteStorage::connect_with_options(path.clone(), false).await else {
            panic!("a pre-0044 database opened without migrations");
        };
        let message = err.to_string();
        assert!(message.contains("0044_event_journal_rekey"), "{message}");
        assert!(message.contains("copy"), "{message}");
        assert_eq!(
            std::fs::read(&path).unwrap(),
            before,
            "the file is untouched"
        );
    }

    /// The second runner waits on the upgrade lock while the first runs
    /// steps, then finds every step recorded and re-runs none of them.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn upgrade_lock_serializes_runners() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("old.db");
        seed_baseline_file(&path);

        let lock = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(format!("{}.upgrade-lock", path.display()))
            .unwrap();
        lock.lock().unwrap();
        let open = tokio::spawn(SqliteStorage::connect(path.clone()));
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        assert!(
            !open.is_finished(),
            "open ran steps without the upgrade lock"
        );
        let conn = Connection::open(&path).unwrap();
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM schema_migrations", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 1, "no step ran while the lock was held");
        lock.unlock().unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(60), open)
            .await
            .expect("open completes once the lock is released")
            .unwrap()
            .expect("open succeeds");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn open_waits_for_a_running_upgrade() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("old.db");
        seed_baseline_file(&path);

        let holder = Connection::open(&path).unwrap();
        holder.execute_batch("BEGIN IMMEDIATE;").unwrap();

        let open = tokio::spawn(SqliteStorage::connect(path.clone()));
        // The lock is released only once the open has shown it is blocked on
        // it: still running after the default five-second busy timeout, by
        // which an open without the migration timeout would have failed with
        // `SQLITE_BUSY`.
        tokio::time::sleep(std::time::Duration::from_millis(5_500)).await;
        assert!(
            !open.is_finished(),
            "open returned while the other connection held its write lock"
        );
        holder.execute_batch("COMMIT;").unwrap();
        drop(holder);

        tokio::time::timeout(std::time::Duration::from_secs(60), open)
            .await
            .expect("open completes once the lock is released")
            .unwrap()
            .expect("open waits for the lock instead of failing with SQLITE_BUSY");
    }

    fn baseline_in_memory() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute("PRAGMA foreign_keys = ON;", []).unwrap();
        conn.execute_batch(LEGACY_BASELINE_SCHEMA).unwrap();
        conn.execute_batch(
            "CREATE TABLE schema_migrations (
                 version TEXT PRIMARY KEY,
                 applied_at INTEGER NOT NULL
             );
             INSERT INTO schema_migrations (version, applied_at) VALUES ('0001_initial_reset', 0);",
        )
        .unwrap();
        conn
    }

    #[test]
    fn unrecorded_table_creating_step_is_accepted() {
        let mut conn = baseline_in_memory();
        apply_migrations(&mut conn).unwrap();
        // The step stored a row in its table, then the upgrade stopped before
        // its record was written.
        conn.execute(
            "INSERT INTO sessions (public_id, created_at, updated_at)
             VALUES ('s-parent', 0, 0)",
            [],
        )
        .unwrap();
        let session_id: i64 = conn
            .query_row(
                "SELECT id FROM sessions WHERE public_id = 's-parent'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        conn.execute(
            "INSERT INTO session_fork_isolation_intents (session_id, intent_json)
             VALUES (?1, '{\"probe\":1}')",
            [session_id],
        )
        .unwrap();
        conn.execute(
            "DELETE FROM schema_migrations WHERE version = '0026_pending_fork_isolation'",
            [],
        )
        .unwrap();
        assert!(table_exists(&conn, "session_fork_isolation_intents"));
        apply_migrations(&mut conn).expect("open accepts the unrecorded step");
        assert!(recorded(&conn, "0026_pending_fork_isolation"));
        let intent: String = conn
            .query_row(
                "SELECT intent_json FROM session_fork_isolation_intents WHERE session_id = ?1",
                [session_id],
                |r| r.get(0),
            )
            .expect("the step's row survives the re-run");
        assert_eq!(intent, "{\"probe\":1}");
    }

    #[test]
    fn every_earlier_step_can_be_repeated() {
        let legacy_steps: Vec<usize> = MIGRATIONS
            .iter()
            .enumerate()
            .filter(|(_, m)| {
                matches!(m.apply, MigrationFn::Legacy(_)) && m.version != "0001_initial_reset"
            })
            .map(|(i, _)| i)
            .collect();
        assert!(legacy_steps.len() >= 41);
        let mut failures = Vec::new();
        for index in legacy_steps {
            let step = &MIGRATIONS[index];
            let mut conn = baseline_in_memory();
            apply_migration_list(&mut conn, &MIGRATIONS[..=index])
                .unwrap_or_else(|e| panic!("{} first run: {e}", step.version));
            conn.execute(
                "DELETE FROM schema_migrations WHERE version = ?1",
                [step.version],
            )
            .unwrap();
            if let Err(err) = apply_migration_list(&mut conn, &MIGRATIONS[..=index]) {
                failures.push(format!("{}: {err}", step.version));
            }
        }
        assert!(
            failures.is_empty(),
            "steps that cannot be re-run (do not edit them, report to the user):\n  {}",
            failures.join("\n  ")
        );
    }
}

/// Where rewind and fork cut history (`session-history-truncation`).
mod history_cuts {
    use super::*;
    use querymt_agent_core::session::store::Session;

    fn text_message(session: &str, id: &str, created_at: i64, parts: usize) -> AgentMessage {
        AgentMessage {
            id: id.into(),
            session_id: session.into(),
            role: ChatRole::User,
            parts: (0..parts)
                .map(|n| MessagePart::Text {
                    content: format!("{id} part {n}"),
                })
                .collect(),
            created_at,
            parent_message_id: None,
            source_provider: None,
            source_model: None,
        }
    }

    async fn new_session(storage: &SqliteStorage) -> Session {
        storage
            .create_session(None, None, None, None)
            .await
            .unwrap()
    }

    /// First text of every message, in history order.
    async fn texts(storage: &SqliteStorage, session: &str) -> Vec<String> {
        storage
            .get_history(session)
            .await
            .unwrap()
            .into_iter()
            .map(|m| match &m.parts[0] {
                MessagePart::Text { content } => content.clone(),
                other => panic!("unexpected part {other:?}"),
            })
            .collect()
    }

    async fn session_count(storage: &SqliteStorage) -> i64 {
        let conn = storage.conn_for_test();
        let guard = conn.lock();
        guard
            .query_row("SELECT COUNT(*) FROM sessions", [], |r| r.get(0))
            .unwrap()
    }

    /// m1..m5 with created_at 1..5.
    async fn five_messages(storage: &SqliteStorage) -> Session {
        let session = new_session(storage).await;
        for n in 1..=5 {
            storage
                .add_message(
                    &session.public_id,
                    text_message(&session.public_id, &format!("m{n}"), n, 1),
                )
                .await
                .unwrap();
        }
        session
    }

    /// m1, m3, m4, m5 stored first and m2 (created second) stored last.
    async fn out_of_order_messages(storage: &SqliteStorage) -> Session {
        let session = new_session(storage).await;
        for n in [1, 3, 4, 5, 2] {
            storage
                .add_message(
                    &session.public_id,
                    text_message(&session.public_id, &format!("m{n}"), n, 1),
                )
                .await
                .unwrap();
        }
        session
    }

    #[tokio::test]
    async fn rewind_removes_the_target_and_later_messages() {
        let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
        let session = five_messages(&storage).await;
        let removed = storage
            .delete_messages_after(&session.public_id, "m3")
            .await
            .unwrap();
        assert_eq!(removed, 3);
        assert_eq!(
            texts(&storage, &session.public_id).await,
            vec!["m1 part 0", "m2 part 0"]
        );
    }

    #[tokio::test]
    async fn rewind_follows_history_order_when_storage_order_differs() {
        let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
        let session = out_of_order_messages(&storage).await;
        let removed = storage
            .delete_messages_after(&session.public_id, "m3")
            .await
            .unwrap();
        assert_eq!(removed, 3);
        assert_eq!(
            texts(&storage, &session.public_id).await,
            vec!["m1 part 0", "m2 part 0"],
            "m2 was stored last but sits before m3 in history order"
        );
    }

    #[tokio::test]
    async fn delete_message_removes_only_the_named_message() {
        let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
        // m2 is stored last but is older than m3..m5 by timestamp.
        let session = out_of_order_messages(&storage).await;
        assert!(
            storage
                .delete_message(&session.public_id, "m2")
                .await
                .unwrap()
        );
        assert_eq!(
            texts(&storage, &session.public_id).await,
            vec!["m1 part 0", "m3 part 0", "m4 part 0", "m5 part 0"],
            "messages with later timestamps are kept"
        );
        let other = new_session(&storage).await;
        assert!(
            !storage
                .delete_message(&other.public_id, "m3")
                .await
                .unwrap(),
            "another session's message is not removed"
        );
        assert!(
            !storage
                .delete_message(&session.public_id, "m2")
                .await
                .unwrap()
        );
        assert_eq!(texts(&storage, &session.public_id).await.len(), 4);
    }

    #[tokio::test]
    async fn rewind_to_another_sessions_message_is_rejected() {
        let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
        let a = five_messages(&storage).await;
        let b = new_session(&storage).await;
        storage
            .add_message(&b.public_id, text_message(&b.public_id, "b-only", 9, 1))
            .await
            .unwrap();
        let err = storage
            .delete_messages_after(&a.public_id, "b-only")
            .await
            .unwrap_err();
        assert!(err.to_string().contains("b-only"), "{err}");
        assert_eq!(texts(&storage, &a.public_id).await.len(), 5);
        assert_eq!(texts(&storage, &b.public_id).await, vec!["b-only part 0"]);
    }

    #[tokio::test]
    async fn unknown_message_id_is_rejected() {
        let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
        let session = five_messages(&storage).await;
        let err = storage
            .delete_messages_after(&session.public_id, "no-such-message")
            .await
            .unwrap_err();
        assert!(err.to_string().contains("no-such-message"), "{err}");
        assert_eq!(texts(&storage, &session.public_id).await.len(), 5);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn message_added_during_a_rewind_is_not_half_removed() {
        for round in 0..20 {
            let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
            let session = five_messages(&storage).await;
            let added = text_message(&session.public_id, "added", 100, 3);
            let rewinder = {
                let storage = storage.clone();
                let id = session.public_id.clone();
                tokio::spawn(async move { storage.delete_messages_after(&id, "m3").await })
            };
            let adder = {
                let storage = storage.clone();
                let id = session.public_id.clone();
                tokio::spawn(async move { storage.add_message(&id, added).await })
            };
            rewinder.await.unwrap().unwrap();
            adder.await.unwrap().unwrap();

            let conn = storage.conn_for_test();
            let guard = conn.lock();
            let (messages, parts): (i64, i64) = guard
                .query_row(
                    "SELECT (SELECT COUNT(*) FROM messages WHERE public_id = 'added'),
                            (SELECT COUNT(*) FROM message_parts
                             WHERE content_json LIKE '%added part %')",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap();
            assert!(
                (messages, parts) == (1, 3) || (messages, parts) == (0, 0),
                "round {round}: added message half removed: {messages} message rows, {parts} parts"
            );
        }
    }

    #[tokio::test]
    async fn fork_holds_the_history_up_to_the_fork_point() {
        let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
        let session = five_messages(&storage).await;
        let fork = storage
            .fork_session_with_context(&session.public_id, "m3", ForkOrigin::User, None, None)
            .await
            .unwrap();
        assert_eq!(
            texts(&storage, &fork).await,
            vec!["m1 part 0", "m2 part 0", "m3 part 0"]
        );
        assert_eq!(texts(&storage, &session.public_id).await.len(), 5);
    }

    #[tokio::test]
    async fn fork_follows_history_order_when_storage_order_differs() {
        let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
        let session = out_of_order_messages(&storage).await;
        let fork = storage
            .fork_session_with_context(&session.public_id, "m3", ForkOrigin::User, None, None)
            .await
            .unwrap();
        assert_eq!(
            texts(&storage, &fork).await,
            vec!["m1 part 0", "m2 part 0", "m3 part 0"],
            "the fork includes m2, stored last, and stops at m3"
        );
    }

    #[tokio::test]
    async fn fork_at_another_sessions_message_is_rejected() {
        let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
        let a = five_messages(&storage).await;
        let b = new_session(&storage).await;
        storage
            .add_message(&b.public_id, text_message(&b.public_id, "b-only", 9, 1))
            .await
            .unwrap();
        let before = session_count(&storage).await;
        for origin in [ForkOrigin::User, ForkOrigin::Delegation] {
            let err = storage
                .fork_session_with_context(&a.public_id, "b-only", origin, None, None)
                .await
                .unwrap_err();
            assert!(err.to_string().contains("b-only"), "{err}");
        }
        assert_eq!(session_count(&storage).await, before, "no session created");
    }
}

/// Reads that report failures instead of hiding them
/// (`session-storage-reliability`).
mod reliability {
    use super::*;
    use querymt_agent_core::session::error::SessionError;
    use std::error::Error as _;

    #[tokio::test]
    async fn corrupt_event_names_itself() {
        let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
        let journal: &dyn EventJournal = &storage;
        let mut stream_seqs = Vec::new();
        for seq in 1..=3 {
            let mut event = new_durable("s-corrupt", AgentEventKind::Cancelled);
            event.session_seq = Some(seq);
            stream_seqs.push(journal.append_durable(&event).await.unwrap().stream_seq);
        }
        let bad = stream_seqs[1];
        {
            let conn = storage.conn_for_test();
            let guard = conn.lock();
            guard
                .execute(
                    "UPDATE event_journal SET payload_json = '{\"type\":\"no_such_event\"}' \
                     WHERE stream_seq = ?1",
                    [bad],
                )
                .unwrap();
        }
        let err = journal
            .load_session_stream("s-corrupt", None, None)
            .await
            .unwrap_err();
        assert!(
            matches!(err, SessionError::SerializationFailed { .. }),
            "{err:?}"
        );
        let message = err.to_string();
        assert!(message.contains("s-corrupt"), "{message}");
        assert!(message.contains(&bad.to_string()), "{message}");
        // The decode error is in the source chain.
        let mut chain = Vec::new();
        let mut source = err.source();
        while let Some(current) = source {
            chain.push(current);
            source = current.source();
        }
        assert!(
            chain
                .iter()
                .any(|e| e.downcast_ref::<serde_json::Error>().is_some()),
            "source chain lacks the decode error: {chain:?}"
        );
    }

    /// Five tool results `call-r1` .. `call-r5` in one session.
    async fn five_results(storage: &SqliteStorage) -> String {
        let session = new_session_id(storage).await;
        let messages = (1..=5)
            .map(|n| tool_result_message(&session, &format!("r{n}"), format!("out {n}"), n))
            .collect();
        store_all(storage, &session, messages).await;
        session
    }

    async fn compaction_times(
        storage: &SqliteStorage,
        session: &str,
    ) -> Vec<(String, Option<i64>)> {
        storage
            .get_history(session)
            .await
            .unwrap()
            .into_iter()
            .flat_map(|m| m.parts)
            .filter_map(|p| match p {
                MessagePart::ToolResult {
                    call_id,
                    compacted_at,
                    ..
                } => Some((call_id, compacted_at)),
                _ => None,
            })
            .collect()
    }

    #[tokio::test]
    async fn only_named_results_are_marked() {
        let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
        let session = five_results(&storage).await;
        let named = vec!["call-r2".to_string(), "call-r4".to_string()];
        assert_eq!(
            storage
                .mark_tool_results_compacted(&session, &named)
                .await
                .unwrap(),
            2
        );
        for (call_id, at) in compaction_times(&storage, &session).await {
            assert_eq!(
                at.is_some(),
                named.contains(&call_id),
                "{call_id} marked: {at:?}"
            );
        }
    }

    #[tokio::test]
    async fn already_marked_results_are_not_counted_again() {
        let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
        let session = five_results(&storage).await;
        let named = vec!["call-r2".to_string(), "call-r4".to_string()];
        storage
            .mark_tool_results_compacted(&session, &named)
            .await
            .unwrap();
        let before = compaction_times(&storage, &session).await;
        assert_eq!(
            storage
                .mark_tool_results_compacted(&session, &named)
                .await
                .unwrap(),
            0
        );
        assert_eq!(compaction_times(&storage, &session).await, before);
    }

    #[tokio::test]
    async fn unrelated_corrupt_result_does_not_fail_marking() {
        let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
        let session = five_results(&storage).await;
        {
            let conn = storage.conn_for_test();
            let guard = conn.lock();
            guard
                .execute(
                    "UPDATE message_parts SET content_json = '{not json' WHERE id = (
                        SELECT mp.id FROM message_parts mp
                        JOIN messages m ON m.id = mp.message_id
                        WHERE m.public_id = 'r1')",
                    [],
                )
                .unwrap();
        }
        let named = vec!["call-r3".to_string()];
        assert_eq!(
            storage
                .mark_tool_results_compacted(&session, &named)
                .await
                .unwrap(),
            1
        );
        let conn = storage.conn_for_test();
        let guard = conn.lock();
        let marked: Option<i64> = guard
            .query_row(
                "SELECT json_extract(mp.content_json, '$.data.compacted_at')
                 FROM message_parts mp JOIN messages m ON m.id = mp.message_id
                 WHERE m.public_id = 'r3'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(marked.is_some());
    }
}

/// Session search follows renames, moves, titles and deletes
/// (`session-search`).
mod session_search {
    use super::*;
    use crate::session::sqlite_storage::migrations::{MIGRATIONS, apply_migration_list};
    use querymt_agent_core::session::domain::IntentSnapshot;
    use querymt_agent_core::session::error::SessionError;
    use querymt_agent_core::session::projection::{SessionScope, ViewStore};
    use time::OffsetDateTime;

    /// Public ids returned by a search, and the reported total.
    async fn search(storage: &SqliteStorage, term: &str) -> (Vec<String>, usize) {
        let view: &dyn ViewStore = storage;
        let (groups, _, total) = view
            .search_sessions(term.to_string(), None, 50, SessionScope::All)
            .await
            .unwrap();
        let ids = groups
            .into_iter()
            .flat_map(|g| g.sessions)
            .map(|s| s.session_id)
            .collect();
        (ids, total)
    }

    async fn named(storage: &SqliteStorage, name: &str, cwd: Option<&str>) -> String {
        storage
            .create_session(Some(name.into()), cwd.map(Into::into), None, None)
            .await
            .unwrap()
            .public_id
    }

    #[tokio::test]
    async fn renamed_session_is_found_by_its_new_name_only() {
        let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
        let id = named(&storage, "zebrafish", None).await;
        storage
            .set_session_name(&id, Some("quokka".into()))
            .await
            .unwrap();
        assert_eq!(search(&storage, "quokka").await.0, vec![id]);
        assert_eq!(search(&storage, "zebrafish").await, (vec![], 0));
    }

    #[tokio::test]
    async fn session_is_found_by_its_title_once_it_has_one() {
        let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
        let session = storage
            .create_session(Some("plain".into()), None, None, None)
            .await
            .unwrap();
        assert_eq!(search(&storage, "billing").await, (vec![], 0));
        storage
            .create_and_set_current_intent_snapshot(
                &session.public_id,
                IntentSnapshot {
                    id: 0,
                    session_id: session.id,
                    task_id: None,
                    summary: "migrate billing tables".to_string(),
                    constraints: None,
                    next_step_hint: None,
                    revision: 1,
                    source: "user_prompt".to_string(),
                    source_ref: None,
                    created_at: OffsetDateTime::now_utc(),
                },
            )
            .await
            .unwrap();
        assert_eq!(search(&storage, "billing").await.0, vec![session.public_id]);
    }

    #[tokio::test]
    async fn changed_working_directory_replaces_the_old_one() {
        let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
        let id = named(&storage, "plain", Some("/work/alpha")).await;
        assert_eq!(search(&storage, "alpha").await.0, vec![id.clone()]);
        storage
            .set_session_cwd(&id, Some("/work/beta".into()))
            .await
            .unwrap();
        assert_eq!(search(&storage, "beta").await.0, vec![id]);
        assert_eq!(search(&storage, "alpha").await, (vec![], 0));
    }

    #[tokio::test]
    async fn deleted_session_is_not_found() {
        let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
        let id = named(&storage, "quokka", None).await;
        assert_eq!(search(&storage, "quokka").await.0, vec![id.clone()]);
        storage.delete_session(&id).await.unwrap();
        assert_eq!(search(&storage, "quokka").await, (vec![], 0));
    }

    #[tokio::test]
    async fn new_session_does_not_inherit_a_deleted_sessions_text() {
        let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
        named(&storage, "other", None).await;
        let quokka = named(&storage, "quokka", None).await;
        storage.delete_session(&quokka).await.unwrap();
        // The new session takes the deleted session's row number.
        let heron = named(&storage, "heron", None).await;
        assert_eq!(search(&storage, "quokka").await, (vec![], 0));
        assert_eq!(search(&storage, "heron").await.0, vec![heron]);
    }

    #[tokio::test]
    async fn messages_do_not_affect_matching() {
        let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
        let id = named(&storage, "quokka", None).await;
        for n in 0..100 {
            storage
                .add_message(
                    &id,
                    stored_message(
                        &id,
                        &format!("m{n}"),
                        ChatRole::User,
                        vec![MessagePart::Text {
                            content: format!("message {n}"),
                        }],
                        n,
                    ),
                )
                .await
                .unwrap();
        }
        assert_eq!(search(&storage, "quokka").await, (vec![id], 1));
        // Message text is not searchable.
        assert_eq!(search(&storage, "message").await, (vec![], 0));
    }

    #[test]
    fn stale_search_text_is_gone_after_upgrade() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute("PRAGMA foreign_keys = ON;", []).unwrap();
        conn.execute_batch(LEGACY_BASELINE_SCHEMA).unwrap();
        conn.execute_batch(
            "CREATE TABLE schema_migrations (
                 version TEXT PRIMARY KEY,
                 applied_at INTEGER NOT NULL
             );
             INSERT INTO schema_migrations (version, applied_at) VALUES ('0001_initial_reset', 0);",
        )
        .unwrap();
        // Everything up to the search rebuild: the old index and its triggers.
        let rebuild = MIGRATIONS
            .iter()
            .position(|m| m.version == "0046_sessions_fts_rebuild")
            .unwrap();
        apply_migration_list(&mut conn, &MIGRATIONS[..rebuild]).unwrap();

        let now = "2026-01-01T00:00:00Z";
        for (public_id, name) in [("sess-a", "zebrafish"), ("sess-b", "heron")] {
            conn.execute(
                "INSERT INTO sessions (public_id, name, created_at, updated_at) VALUES (?1, ?2, ?3, ?3)",
                rusqlite::params![public_id, name, now],
            )
            .unwrap();
        }
        conn.execute(
            "UPDATE sessions SET name = 'quokka' WHERE public_id = 'sess-a'",
            [],
        )
        .unwrap();
        conn.execute("DELETE FROM sessions WHERE public_id = 'sess-b'", [])
            .unwrap();
        // The old triggers left the old text in the index.
        let raw = |conn: &Connection, term: &str| -> i64 {
            conn.query_row(
                "SELECT COUNT(*) FROM sessions_fts WHERE sessions_fts MATCH ?1",
                [term],
                |r| r.get(0),
            )
            .unwrap()
        };
        assert_eq!(raw(&conn, "zebrafish"), 1, "old index keeps stale text");

        apply_migrations(&mut conn).unwrap();

        let found = |conn: &Connection, term: &str| -> Vec<String> {
            let mut stmt = conn
                .prepare(
                    "SELECT s.public_id FROM sessions_fts f JOIN sessions s ON s.id = f.rowid \
                     WHERE sessions_fts MATCH ?1",
                )
                .unwrap();
            stmt.query_map([term], |r| r.get(0))
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap()
        };
        assert_eq!(found(&conn, "quokka"), vec!["sess-a".to_string()]);
        assert!(found(&conn, "zebrafish").is_empty());
        assert!(found(&conn, "heron").is_empty());
        assert_eq!(raw(&conn, "zebrafish"), 0);
        assert_eq!(raw(&conn, "heron"), 0);
    }

    #[tokio::test]
    async fn storage_failure_is_not_an_empty_result() {
        let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
        named(&storage, "quokka", None).await;
        storage
            .run_blocking(|conn| conn.execute_batch("DROP TABLE sessions_fts;"))
            .await
            .unwrap();
        let view: &dyn ViewStore = &storage;
        let err = view
            .search_sessions("quokka".to_string(), None, 20, SessionScope::All)
            .await
            .unwrap_err();
        assert!(matches!(err, SessionError::Database(_)), "{err:?}");
    }
}

/// The old-shape journal helpers shared by the upgrade scenarios: a database
/// that has every step before the journal cleanup (`0043`) applied.
mod journal_upgrade {
    use super::*;
    use crate::session::sqlite_storage::migrations::apply_migration_list;

    const NOW: &str = "2026-01-01T00:00:00Z";

    /// Brings `conn` to the state just before `0043`: the old journal table
    /// with its counter, no `journal_sessions`.
    fn make_old(conn: &mut Connection) {
        conn.execute("PRAGMA foreign_keys = ON;", []).unwrap();
        conn.execute_batch(LEGACY_BASELINE_SCHEMA).unwrap();
        conn.execute_batch(
            "CREATE TABLE schema_migrations (
                 version TEXT PRIMARY KEY,
                 applied_at INTEGER NOT NULL
             );
             INSERT INTO schema_migrations (version, applied_at) VALUES ('0001_initial_reset', 0);",
        )
        .unwrap();
        let cut = MIGRATIONS
            .iter()
            .position(|m| m.version == "0043_remove_deleted_session_leftovers")
            .unwrap();
        apply_migration_list(conn, &MIGRATIONS[..cut]).unwrap();
    }

    fn old_database() -> Connection {
        let mut conn = Connection::open_in_memory().unwrap();
        make_old(&mut conn);
        conn
    }

    /// One row of the old journal.
    struct OldEvent<'a> {
        event_id: &'a str,
        stream_seq: i64,
        session: &'a str,
        session_seq: Option<i64>,
        timestamp: i64,
        /// `(source_node, source_node_id, source_seq)` of a relayed event.
        relayed: Option<(&'a str, &'a str, i64)>,
    }

    impl<'a> OldEvent<'a> {
        fn local(event_id: &'a str, stream_seq: i64, session: &'a str) -> Self {
            Self {
                event_id,
                stream_seq,
                session,
                session_seq: None,
                timestamp: 100 + stream_seq,
                relayed: None,
            }
        }
    }

    fn insert_old(conn: &Connection, e: &OldEvent) {
        let kind = AgentEventKind::Cancelled;
        let (node, node_id, source_seq) = match e.relayed {
            Some((n, id, s)) => (Some(n), Some(id), Some(s)),
            None => (None, None, None),
        };
        conn.execute(
            "INSERT INTO event_journal \
             (event_id, stream_seq, session_id, session_seq, timestamp, origin, source_node, \
              source_node_id, source_seq, kind, payload_json) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            rusqlite::params![
                e.event_id,
                e.stream_seq,
                e.session,
                e.session_seq,
                e.timestamp,
                if e.relayed.is_some() {
                    "remote"
                } else {
                    "local"
                },
                node,
                node_id,
                source_seq,
                kind.tag(),
                serde_json::to_string(&kind).unwrap(),
            ],
        )
        .unwrap();
    }

    fn set_counter(conn: &Connection, next_seq: i64) {
        conn.execute("UPDATE event_journal_seq SET next_seq = ?1", [next_seq])
            .unwrap();
    }

    fn insert_session(conn: &Connection, public_id: &str) {
        conn.execute(
            "INSERT INTO sessions (public_id, created_at, updated_at) VALUES (?1, ?2, ?2)",
            rusqlite::params![public_id, NOW],
        )
        .unwrap();
    }

    fn insert_bookmark(conn: &Connection, session_id: &str) {
        conn.execute(
            "INSERT INTO remote_session_bookmarks (session_id, node_id, peer_label, created_at) \
             VALUES (?1, 'node-a', 'peer', 1)",
            [session_id],
        )
        .unwrap();
    }

    fn events_of(conn: &Connection, session: &str) -> i64 {
        conn.query_row(
            "SELECT COUNT(*) FROM event_journal e \
             JOIN journal_sessions j ON j.id = e.session_ref WHERE j.public_id = ?1",
            [session],
            |r| r.get(0),
        )
        .unwrap()
    }

    fn rows_of(conn: &Connection, table: &str, session: &str) -> i64 {
        conn.query_row(
            &format!("SELECT COUNT(*) FROM {table} WHERE session_id = ?1"),
            [session],
            |r| r.get(0),
        )
        .unwrap()
    }

    #[test]
    fn journal_of_a_previously_deleted_session_is_removed() {
        let mut conn = old_database();
        insert_session(&conn, "alive");
        insert_old(&conn, &OldEvent::local("alive-1", 1, "alive"));
        for n in 0..100 {
            insert_old(&conn, &OldEvent::local(&format!("gone-{n}"), 2 + n, "gone"));
        }
        conn.execute(
            "INSERT INTO profile_bindings (session_id, profile_id) VALUES ('gone', 'p1')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO event_journal_history_epoch (session_id, epoch) VALUES ('gone', 2)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO remote_session_sync (session_id, source_node_id, source_seq) \
             VALUES ('gone', 'node-a', 3)",
            [],
        )
        .unwrap();
        apply_migrations(&mut conn).unwrap();

        assert_eq!(events_of(&conn, "gone"), 0);
        assert_eq!(rows_of(&conn, "profile_bindings", "gone"), 0);
        assert_eq!(rows_of(&conn, "event_journal_history_epoch", "gone"), 0);
        assert_eq!(rows_of(&conn, "remote_session_sync", "gone"), 0);
        assert_eq!(events_of(&conn, "alive"), 1);
    }

    fn relayed_old(conn: &Connection, session: &str, count: i64) {
        for n in 1..=count {
            insert_old(
                conn,
                &OldEvent {
                    event_id: &format!("{session}-r{n}"),
                    stream_seq: n,
                    session,
                    session_seq: Some(n),
                    timestamp: 100 + n,
                    relayed: Some(("peer", "node-a", n)),
                },
            );
        }
    }

    #[test]
    fn bookmarked_remote_session_is_kept() {
        let mut conn = old_database();
        relayed_old(&conn, "rem", 5);
        insert_bookmark(&conn, "rem");
        apply_migrations(&mut conn).unwrap();
        assert_eq!(events_of(&conn, "rem"), 5);
    }

    #[test]
    fn relayed_events_without_a_bookmark_are_kept() {
        let mut conn = old_database();
        relayed_old(&conn, "rem", 5);
        apply_migrations(&mut conn).unwrap();
        assert_eq!(events_of(&conn, "rem"), 5);
    }

    #[test]
    fn existing_session_is_kept_by_the_cleanup() {
        let mut conn = old_database();
        insert_session(&conn, "alive");
        for n in 1..=7 {
            insert_old(&conn, &OldEvent::local(&format!("e{n}"), n, "alive"));
        }
        apply_migrations(&mut conn).unwrap();
        let order: Vec<i64> = conn
            .prepare(
                "SELECT stream_seq FROM event_journal e \
                 JOIN journal_sessions j ON j.id = e.session_ref \
                 WHERE j.public_id = 'alive' ORDER BY stream_seq",
            )
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(order, (1..=7).collect::<Vec<_>>());
    }

    #[test]
    fn content_store_is_added_to_a_database_that_recorded_0046_without_0045() {
        // The shape of a released database: `0043`, `0044` and `0046` applied.
        let mut conn = old_database();
        insert_session(&conn, "s1");
        for n in 1..=3 {
            insert_old(&conn, &OldEvent::local(&format!("e{n}"), n, "s1"));
        }
        let skip_0045: Vec<_> = MIGRATIONS
            .iter()
            .filter(|m| m.version != "0045_content_store")
            .collect();
        let cut = MIGRATIONS
            .iter()
            .position(|m| m.version == "0043_remove_deleted_session_leftovers")
            .unwrap();
        for migration in skip_0045.iter().filter(|m| {
            MIGRATIONS
                .iter()
                .position(|x| x.version == m.version)
                .unwrap()
                >= cut
        }) {
            let tx = conn.transaction().unwrap();
            let crate::session::sqlite_storage::migrations::MigrationFn::Atomic(apply) =
                migration.apply
            else {
                panic!("expected an atomic step");
            };
            apply(&tx).unwrap();
            tx.execute(
                "INSERT INTO schema_migrations (version, applied_at) VALUES (?1, 0)",
                [migration.version],
            )
            .unwrap();
            tx.commit().unwrap();
        }
        let has = |conn: &Connection, table: &str| -> bool {
            conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name = ?1)",
                [table],
                |r| r.get(0),
            )
            .unwrap()
        };
        assert!(!has(&conn, "content_blobs"));

        apply_migrations(&mut conn).unwrap();

        for table in [
            "content_blobs",
            "message_part_blobs",
            "event_blobs",
            "storage_maintenance",
        ] {
            assert!(has(&conn, table), "{table}");
        }
        let target: i64 = conn
            .query_row(
                "SELECT value FROM storage_maintenance WHERE key = 'events_target'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(target, 3);
        assert_eq!(events_of(&conn, "s1"), 3);
    }

    /// Generates an old-shape journal of about 1 GiB, upgrades it and runs
    /// `VACUUM`, printing both durations (task 5.6). Gated: it needs several
    /// GiB of temporary disk space and minutes of time.
    #[test]
    #[ignore = "set QMT_RUN_UPGRADE_TIMING=1 and run with --run-ignored only"]
    fn upgrade_time_on_a_one_gib_journal() {
        if std::env::var("QMT_RUN_UPGRADE_TIMING").as_deref() != Ok("1") {
            eprintln!("QMT_RUN_UPGRADE_TIMING is not 1: skipped");
            return;
        }
        use std::time::Instant;
        const ROWS: i64 = 253_000;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("big.db");
        let mut conn = Connection::open(&path).unwrap();
        conn.query_row("PRAGMA journal_mode=WAL", [], |r| r.get::<_, String>(0))
            .unwrap();
        make_old(&mut conn);
        let started = Instant::now();
        conn.execute_batch(&format!(
            "BEGIN;
             WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM n WHERE i < 199)
             INSERT INTO sessions (public_id, created_at, updated_at)
             SELECT 'session-' || i, '{NOW}', '{NOW}' FROM n;
             WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < {ROWS})
             INSERT INTO event_journal
                 (event_id, stream_seq, session_id, session_seq, timestamp, origin, kind, payload_json)
             SELECT printf('%08x-0000-4000-8000-%012x', i, i), i, 'session-' || (i % 200),
                    i / 200 + 1, 1700000000 + i, 'local', 'cancelled',
                    '{{\"type\":\"cancelled\",\"pad\":\"' || hex(randomblob(1000)) || '\"}}'
             FROM n;
             UPDATE event_journal_seq SET next_seq = {ROWS} + 1;
             COMMIT;"
        ))
        .unwrap();
        let size = |path: &std::path::Path| {
            std::fs::metadata(path).unwrap().len() as f64 / 1_073_741_824.0
        };
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
            .unwrap();
        eprintln!(
            "generated {ROWS} events, {:.2} GiB, in {:.1?}",
            size(&path),
            started.elapsed()
        );

        let started = Instant::now();
        apply_migrations(&mut conn).unwrap();
        let migration = started.elapsed();
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
            .unwrap();
        let after_migration = size(&path);

        let started = Instant::now();
        conn.execute_batch("VACUUM;").unwrap();
        let vacuum = started.elapsed();
        eprintln!(
            "UPGRADE-TIMING migration {migration:.1?} (file {after_migration:.2} GiB), \
             VACUUM {vacuum:.1?} (file {:.2} GiB)",
            size(&path)
        );
    }

    /// A file database in the old shape, opened through `connect`.
    async fn upgraded(seed: impl FnOnce(&Connection)) -> (SqliteStorage, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("old.db");
        {
            let mut conn = Connection::open(&path).unwrap();
            make_old(&mut conn);
            seed(&conn);
        }
        let storage = SqliteStorage::connect(path).await.unwrap();
        (storage, dir)
    }

    #[tokio::test]
    async fn journal_survives_the_upgrade() {
        let uuid_a = "0190a1b2-c3d4-7e5f-8a6b-7c8d9e0f1a2b";
        let uuid_b = "0190a1b2-c3d4-7e5f-8a6b-7c8d9e0f1a2c";
        let (storage, _dir) = upgraded(|conn| {
            insert_session(conn, "s1");
            insert_session(conn, "s2");
            let mut local = OldEvent::local(uuid_a, 1, "s1");
            local.session_seq = Some(1);
            insert_old(conn, &local);
            // Not a UUID: kept as text.
            insert_old(conn, &OldEvent::local("evt-2", 2, "s1"));
            insert_old(conn, &OldEvent::local(uuid_b, 3, "s2"));
            insert_old(
                conn,
                &OldEvent {
                    event_id: "relayed-4",
                    stream_seq: 4,
                    session: "s1",
                    session_seq: Some(1),
                    timestamp: 777,
                    relayed: Some(("peer-x", "node-a", 9)),
                },
            );
            let mut later = OldEvent::local("evt-5", 5, "s1");
            later.session_seq = Some(2);
            insert_old(conn, &later);
            set_counter(conn, 6);
        })
        .await;

        let s1 = storage.load_session_stream("s1", None, None).await.unwrap();
        let shape: Vec<_> = s1
            .iter()
            .map(|e| {
                (
                    e.event_id.clone(),
                    e.stream_seq,
                    e.session_seq,
                    e.timestamp,
                    matches!(e.origin, EventOrigin::Remote),
                    e.source_node.clone(),
                    e.kind.tag(),
                )
            })
            .collect();
        assert_eq!(
            shape,
            vec![
                (uuid_a.to_string(), 1, 1, 101, false, None, "cancelled"),
                ("evt-2".to_string(), 2, 0, 102, false, None, "cancelled"),
                (
                    "relayed-4".to_string(),
                    4,
                    1,
                    777,
                    true,
                    Some("peer-x".to_string()),
                    "cancelled"
                ),
                ("evt-5".to_string(), 5, 2, 105, false, None, "cancelled"),
            ]
        );
        let s2 = storage.load_session_stream("s2", None, None).await.unwrap();
        assert_eq!(s2.len(), 1);
        assert_eq!(s2[0].event_id, uuid_b);
        assert_eq!(s2[0].session_id, "s2");
        // The stored id is the 16-byte form for UUIDs and text otherwise.
        let conn = storage.conn_for_test();
        let conn = conn.lock();
        let types: Vec<String> = conn
            .prepare("SELECT typeof(event_id) FROM event_journal ORDER BY stream_seq")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(types, ["blob", "text", "blob", "text", "text"]);
    }

    #[tokio::test]
    async fn remote_sync_progress_survives_the_upgrade() {
        let (storage, _dir) = upgraded(|conn| {
            relayed_old(conn, "rem", 3);
            insert_bookmark(conn, "rem");
            conn.execute(
                "INSERT INTO remote_session_sync (session_id, source_node_id, source_seq, complete) \
                 VALUES ('rem', 'node-a', 3, 0)",
                [],
            )
            .unwrap();
            set_counter(conn, 4);
        })
        .await;

        let mut again = new_durable("rem", AgentEventKind::Cancelled);
        again.origin = EventOrigin::Remote;
        again.source_node = Some("peer".into());
        again.source_node_id = Some("node-a".into());
        again.source_seq = Some(2);
        assert!(
            storage
                .append_durable_from_source(&again)
                .await
                .unwrap()
                .is_none(),
            "a redelivered event is a duplicate"
        );
        assert_eq!(
            storage.remote_sync_cursor("rem", "node-a").await.unwrap(),
            Some(3)
        );
        assert_eq!(
            storage.latest_source_seq("rem", "node-a").await.unwrap(),
            Some(3)
        );
        assert_eq!(
            storage
                .load_session_stream("rem", None, None)
                .await
                .unwrap()
                .len(),
            3
        );
    }

    #[tokio::test]
    async fn numbering_continues_past_deleted_events() {
        let (storage, _dir) = upgraded(|conn| {
            insert_session(conn, "s1");
            for n in 1..=7 {
                insert_old(conn, &OldEvent::local(&format!("e{n}"), n, "s1"));
            }
            // Ten numbers were issued; the three newest events were removed.
            set_counter(conn, 11);
        })
        .await;
        let appended = storage
            .append_durable(&new_durable("s1", AgentEventKind::Cancelled))
            .await
            .unwrap();
        assert!(appended.stream_seq > 10, "got {}", appended.stream_seq);
    }
}

/// Index-served recovery reads and latest-per-session lookups
/// (`session-event-stream`, `recent-model-usage`).
mod journal_queries {
    use super::*;
    use crate::session::sqlite_storage::event_journal::{
        LAST_PROVIDER_CHANGED_SQL, LATEST_SOURCE_SEQ_SQL, LOAD_SESSION_RANGE_SQL,
    };
    use crate::session::sqlite_storage::view_store::{latest_finish_reason_sql, recent_models_sql};
    use querymt::chat::FinishReason;

    /// `EXPLAIN QUERY PLAN` with the first parameter bound as text and the
    /// rest as integers.
    fn plan(conn: &Connection, sql: &str, params: usize) -> Vec<String> {
        let mut stmt = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
        let values: Vec<rusqlite::types::Value> = (0..params)
            .map(|n| match n {
                0 => rusqlite::types::Value::Text("s1".into()),
                _ => rusqlite::types::Value::Integer(n as i64),
            })
            .collect();
        stmt.query_map(rusqlite::params_from_iter(values), |row| {
            row.get::<_, String>(3)
        })
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
    }

    fn sequenced(session: &str, seq: i64) -> NewDurableEvent {
        let mut event = new_durable(session, AgentEventKind::Cancelled);
        event.session_seq = Some(seq);
        event
    }

    fn relayed(session: &str, seq: i64, source_seq: i64) -> NewDurableEvent {
        let mut event = sequenced(session, seq);
        event.origin = EventOrigin::Remote;
        event.source_node = Some("peer".into());
        event.source_node_id = Some("node-a".into());
        event.source_seq = Some(source_seq);
        event
    }

    fn provider_changed(session: &str, provider: &str, model: &str) -> NewDurableEvent {
        new_durable(
            session,
            AgentEventKind::ProviderChanged {
                provider: provider.into(),
                model: model.into(),
                config_id: 1,
                context_limit: None,
                provider_node_id: None,
                model_id: None,
                compact_at: None,
            },
        )
    }

    fn request_end(finish: FinishReason) -> AgentEventKind {
        serde_json::from_value(serde_json::json!({
            "type": "llm_request_end",
            "data": {
                "usage": null,
                "tool_calls": 0,
                "finish_reason": finish,
                "cost_usd": null,
                "cumulative_cost_usd": null,
                "context_tokens": 0,
                "metrics": {"steps": 0, "turns": 0},
            }
        }))
        .unwrap()
    }

    async fn session_in(storage: &SqliteStorage, cwd: &str) -> String {
        storage
            .create_session(None, Some(cwd.into()), None, None)
            .await
            .unwrap()
            .public_id
    }

    #[tokio::test]
    async fn range_read_uses_the_per_session_order_indexes() {
        let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
        let conn = storage.conn_for_test();
        let conn = conn.lock();
        let steps = plan(&conn, LOAD_SESSION_RANGE_SQL, 3);
        assert!(
            steps
                .iter()
                .any(|s| s.contains("idx_event_journal_session_order")),
            "plan: {steps:?}"
        );
        assert!(
            steps
                .iter()
                .any(|s| s.contains("idx_event_journal_relayed_order")),
            "plan: {steps:?}"
        );
        assert!(
            steps.iter().any(|s| s.contains("MERGE (UNION ALL)")),
            "the two ordered branches are merged, plan: {steps:?}"
        );
        for index in [
            "idx_event_journal_session_order",
            "idx_event_journal_relayed_order",
        ] {
            assert!(
                steps.iter().any(|s| s.contains(index)
                    && s.contains("session_ref=? AND session_seq>? AND session_seq<?")),
                "{index} is searched by session and number range, plan: {steps:?}"
            );
        }
        assert!(
            !steps.iter().any(|s| s.contains("TEMP B-TREE")),
            "no temporary sort, plan: {steps:?}"
        );
        assert!(
            !steps
                .iter()
                .any(|s| s.contains("idx_event_journal_session_seq")),
            "no search bounded by session alone, plan: {steps:?}"
        );
    }

    #[tokio::test]
    async fn range_read_returns_local_and_relayed_events_in_order() {
        let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
        // Local numbers 1, 3, 5 and relayed numbers 2, 4, 6, stored interleaved.
        for event in [
            sequenced("s1", 5),
            relayed("s1", 2, 20),
            sequenced("s1", 1),
            relayed("s1", 6, 60),
            sequenced("s1", 3),
            relayed("s1", 4, 40),
        ] {
            if event.source_node_id.is_some() {
                storage.append_durable_from_source(&event).await.unwrap();
            } else {
                storage.append_durable(&event).await.unwrap();
            }
        }
        storage.append_durable(&sequenced("s2", 2)).await.unwrap();
        let events = storage.load_session_range("s1", 0, None).await.unwrap();
        let numbers: Vec<i64> = events.iter().map(|e| e.session_seq).collect();
        assert_eq!(numbers, [1, 2, 3, 4, 5, 6]);
        assert!(events.iter().all(|e| e.session_id == "s1"));
        let bounded = storage.load_session_range("s1", 1, Some(4)).await.unwrap();
        let numbers: Vec<i64> = bounded.iter().map(|e| e.session_seq).collect();
        assert_eq!(numbers, [2, 3, 4]);
    }

    #[tokio::test]
    async fn highest_remote_number_is_read_from_the_source_index() {
        let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
        let conn = storage.conn_for_test();
        let conn = conn.lock();
        let steps = plan(&conn, LATEST_SOURCE_SEQ_SQL, 2);
        assert!(
            steps
                .iter()
                .any(|s| s.contains("idx_event_journal_source_identity")),
            "plan: {steps:?}"
        );
        assert!(
            !steps
                .iter()
                .any(|s| s.contains("idx_event_journal_session_seq") || s.starts_with("SCAN")),
            "no other row of the session is read, plan: {steps:?}"
        );
    }

    #[tokio::test]
    async fn latest_finish_reason_reads_one_row_per_listed_session() {
        let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
        let conn = storage.conn_for_test();
        {
            let conn = conn.lock();
            let steps = plan(&conn, &latest_finish_reason_sql(), 1);
            assert!(
                steps
                    .iter()
                    .any(|s| s.contains("idx_event_journal_request_end")),
                "plan: {steps:?}"
            );
            assert!(
                !steps.iter().any(|s| s.contains("TEMP B-TREE")),
                "stops after the newest row without a sort, plan: {steps:?}"
            );
            assert!(
                !steps
                    .iter()
                    .any(|s| s.contains("idx_event_journal_session_seq")),
                "plan: {steps:?}"
            );
        }

        // Behaviour: the newest finished request decides, per session.
        let a = session_in(&storage, "/w").await;
        let b = session_in(&storage, "/w").await;
        let none = session_in(&storage, "/w").await;
        for (session, finish) in [
            (&a, FinishReason::Length),
            (&b, FinishReason::Error),
            (&a, FinishReason::Stop),
        ] {
            storage
                .append_durable(&new_durable(session, request_end(finish)))
                .await
                .unwrap();
        }
        storage
            .append_durable(&new_durable(&a, AgentEventKind::Cancelled))
            .await
            .unwrap();
        // A newer request without a reason does not hide the last known one.
        let mut no_reason = serde_json::to_value(request_end(FinishReason::Stop)).unwrap();
        no_reason["data"]["finish_reason"] = serde_json::Value::Null;
        storage
            .append_durable(&new_durable(&b, serde_json::from_value(no_reason).unwrap()))
            .await
            .unwrap();
        let view: &dyn ViewStore = &storage;
        let stats = view
            .get_session_list_meta_stats(&[a.clone(), b.clone(), none.clone()])
            .await
            .unwrap();
        assert_eq!(stats[&a].last_finish_reason, Some(FinishReason::Stop));
        assert_eq!(stats[&b].last_finish_reason, Some(FinishReason::Error));
        assert_eq!(stats[&none].last_finish_reason, None);
    }

    #[tokio::test]
    async fn last_selection_is_read_from_its_own_index() {
        let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
        let conn = storage.conn_for_test();
        let conn = conn.lock();
        let steps = plan(&conn, LAST_PROVIDER_CHANGED_SQL, 1);
        assert!(
            steps
                .iter()
                .any(|s| s.contains("idx_event_journal_provider_changed")),
            "plan: {steps:?}"
        );
        assert!(
            !steps.iter().any(|s| s.contains("TEMP B-TREE")),
            "the index gives the order, plan: {steps:?}"
        );
        assert!(
            !steps.iter().any(|s| s.contains("event_journal")
                && s.starts_with("SCAN")
                && !s.contains("idx_event_journal_provider_changed")),
            "plan: {steps:?}"
        );
    }

    #[tokio::test]
    async fn model_selections_are_read_from_their_own_index() {
        let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
        let conn = storage.conn_for_test();
        let conn = conn.lock();
        let steps = plan(&conn, &recent_models_sql(), 0);
        assert!(
            steps
                .iter()
                .any(|s| s.contains("idx_event_journal_provider_changed")),
            "plan: {steps:?}"
        );
        assert!(
            !steps
                .iter()
                .any(|s| s.contains("idx_event_journal_session_seq")),
            "no other journal rows are read, plan: {steps:?}"
        );
        assert!(
            !steps.iter().any(|s| s.contains("event_journal")
                && s.starts_with("SCAN")
                && !s.contains("idx_event_journal_provider_changed")),
            "plan: {steps:?}"
        );
    }

    #[tokio::test]
    async fn pairs_are_ordered_by_latest_selection() {
        let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
        let s1 = session_in(&storage, "/w").await;
        let s2 = session_in(&storage, "/w").await;
        for (session, model) in [(&s1, "a"), (&s2, "b"), (&s1, "a")] {
            storage
                .append_durable(&provider_changed(session, "p", model))
                .await
                .unwrap();
        }
        let view: &dyn ViewStore = &storage;
        let report = view.get_recent_models_view(10).await.unwrap();
        let models: Vec<&str> = report.by_workspace[&Some("/w".to_string())]
            .iter()
            .map(|e| e.model.as_str())
            .collect();
        assert_eq!(models, ["a", "b"]);
    }

    #[tokio::test]
    async fn limit_applies_per_workspace() {
        let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
        let w1 = session_in(&storage, "/w1").await;
        let w2 = session_in(&storage, "/w2").await;
        for model in ["a", "b", "c"] {
            storage
                .append_durable(&provider_changed(&w1, "p", model))
                .await
                .unwrap();
        }
        storage
            .append_durable(&provider_changed(&w2, "p", "z"))
            .await
            .unwrap();
        let view: &dyn ViewStore = &storage;
        let report = view.get_recent_models_view(2).await.unwrap();
        let models: Vec<&str> = report.by_workspace[&Some("/w1".to_string())]
            .iter()
            .map(|e| e.model.as_str())
            .collect();
        assert_eq!(models, ["c", "b"]);
        assert_eq!(report.by_workspace[&Some("/w2".to_string())].len(), 1);
    }

    #[tokio::test]
    async fn no_selections_yields_an_empty_report() {
        let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
        session_in(&storage, "/w").await;
        let view: &dyn ViewStore = &storage;
        let report = view.get_recent_models_view(10).await.unwrap();
        assert!(report.by_workspace.is_empty());
    }

    #[tokio::test]
    async fn last_used_time_is_the_selection_time() {
        let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
        let s = session_in(&storage, "/w").await;
        storage
            .append_durable(&provider_changed(&s, "p", "m"))
            .await
            .unwrap();
        let view: &dyn ViewStore = &storage;
        let report = view.get_recent_models_view(10).await.unwrap();
        let entry = &report.by_workspace[&Some("/w".to_string())][0];
        let age = (time::OffsetDateTime::now_utc() - entry.last_used).whole_seconds();
        assert!((0..=5).contains(&age), "last used {age} s ago");
    }

    #[tokio::test]
    async fn use_count_counts_selections() {
        let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
        let s1 = session_in(&storage, "/w").await;
        let s2 = session_in(&storage, "/w").await;
        for session in [&s1, &s2, &s1] {
            storage
                .append_durable(&provider_changed(session, "p", "m"))
                .await
                .unwrap();
        }
        let view: &dyn ViewStore = &storage;
        let report = view.get_recent_models_view(10).await.unwrap();
        let entries = &report.by_workspace[&Some("/w".to_string())];
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].use_count, 3);
    }
}

/// Deleting a session and dismissing a remote session (`session-deletion`).
mod session_deletion {
    use super::*;
    use querymt_agent_core::session::error::SessionError;

    fn text_message(session: &str, id: &str, created_at: i64) -> AgentMessage {
        stored_message(
            session,
            id,
            ChatRole::User,
            vec![MessagePart::Text {
                content: format!("text of {id}"),
            }],
            created_at,
        )
    }

    async fn session_with_events(storage: &SqliteStorage, events: usize) -> String {
        let id = new_session_id(storage).await;
        storage
            .add_message(&id, text_message(&id, &format!("m-{id}"), 1))
            .await
            .unwrap();
        for n in 1..=events {
            let mut event = new_durable(&id, AgentEventKind::Cancelled);
            event.session_seq = Some(n as i64);
            storage.append_durable(&event).await.unwrap();
        }
        id
    }

    /// A stored attempt and a settlement of `session` (the journal row must
    /// exist already).
    fn add_cost_rows(storage: &SqliteStorage, session: &str) {
        let conn = storage.conn_for_test();
        let conn = conn.lock();
        for kind in ["llm_attempt_started", "llm_attempt_settled"] {
            let rows = conn
                .execute(
                    "INSERT INTO event_journal \
                     (session_ref, timestamp, origin, kind, event_id, payload_json) \
                     SELECT id, 1, 'local', ?2, randomblob(16), ?3 \
                     FROM journal_sessions WHERE public_id = ?1",
                    rusqlite::params![
                        session,
                        kind,
                        serde_json::to_string(&AgentEventKind::Cancelled).unwrap()
                    ],
                )
                .unwrap();
            assert_eq!(rows, 1);
        }
    }

    fn cost_rows(storage: &SqliteStorage, session: &str) -> i64 {
        let conn = storage.conn_for_test();
        let conn = conn.lock();
        conn.query_row(
            "SELECT COUNT(*) FROM event_journal e \
             JOIN journal_sessions j ON j.id = e.session_ref \
             WHERE j.public_id = ?1 AND e.kind IN ('llm_attempt_started', 'llm_attempt_settled')",
            [session],
            |r| r.get(0),
        )
        .unwrap()
    }

    fn count(storage: &SqliteStorage, sql: &str, id: &str) -> i64 {
        let conn = storage.conn_for_test();
        let conn = conn.lock();
        conn.query_row(sql, [id], |r| r.get(0)).unwrap()
    }

    /// Makes removing a journal session fail, as a full disk or a locked
    /// file would.
    fn fail_journal_deletes(storage: &SqliteStorage) {
        let conn = storage.conn_for_test();
        let conn = conn.lock();
        conn.execute_batch(
            "CREATE TEMP TRIGGER fail_journal_sessions_delete BEFORE DELETE ON journal_sessions \
             BEGIN SELECT RAISE(ABORT, 'journal delete failed'); END;",
        )
        .unwrap();
    }

    fn bookmark(session: &str) -> RemoteSessionBookmark {
        RemoteSessionBookmark {
            session_id: session.to_string(),
            node_id: "node-a".into(),
            peer_label: "peer".into(),
            cwd: None,
            created_at: 1,
            title: None,
            fork_origin: None,
        }
    }

    async fn relay(storage: &SqliteStorage, session: &str, seq: i64) -> bool {
        let mut event = new_durable(session, AgentEventKind::Cancelled);
        event.origin = EventOrigin::Remote;
        event.source_node = Some("peer".into());
        event.source_node_id = Some("node-a".into());
        event.source_seq = Some(seq);
        event.session_seq = Some(seq);
        storage
            .append_durable_from_source(&event)
            .await
            .unwrap()
            .is_some()
    }

    #[tokio::test]
    async fn deleted_session_leaves_no_journal_events() {
        let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
        let doomed = session_with_events(&storage, 200).await;
        let kept = session_with_events(&storage, 3).await;
        assert_eq!(
            storage
                .load_session_stream(&doomed, None, None)
                .await
                .unwrap()
                .len(),
            200
        );
        storage.delete_session(&doomed).await.unwrap();
        assert!(
            storage
                .load_session_stream(&doomed, None, None)
                .await
                .unwrap()
                .is_empty()
        );
        let global = storage.load_global_stream(None, None).await.unwrap();
        assert!(global.iter().all(|e| e.session_id != doomed));
        assert_eq!(global.len(), 3);
        assert_eq!(
            storage
                .load_session_stream(&kept, None, None)
                .await
                .unwrap()
                .len(),
            3
        );
    }

    #[tokio::test]
    async fn deleted_session_leaves_no_cost_records() {
        let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
        let doomed = session_with_events(&storage, 2).await;
        add_cost_rows(&storage, &doomed);
        assert_eq!(cost_rows(&storage, &doomed), 2);
        storage.delete_session(&doomed).await.unwrap();
        let conn = storage.conn_for_test();
        let conn = conn.lock();
        let left: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM event_journal \
                 WHERE kind IN ('llm_attempt_started', 'llm_attempt_settled')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(left, 0);
    }

    #[tokio::test]
    async fn deleted_session_leaves_no_per_session_state() {
        let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
        let id = session_with_events(&storage, 5).await;
        storage.set_profile_binding(&id, "profile-1").await.unwrap();
        // A rewind bumps the history epoch.
        storage
            .delete_session_events_range(&id, 4, None)
            .await
            .unwrap();
        storage
            .advance_remote_sync_cursor(&id, "node-a", 7, false)
            .await
            .unwrap();
        assert_eq!(storage.history_epoch(&id).await.unwrap(), 1);

        storage.delete_session(&id).await.unwrap();

        assert_eq!(
            count(
                &storage,
                "SELECT COUNT(*) FROM profile_bindings WHERE session_id = ?1",
                &id
            ),
            0
        );
        assert_eq!(
            count(
                &storage,
                "SELECT COUNT(*) FROM event_journal_history_epoch WHERE session_id = ?1",
                &id
            ),
            0
        );
        assert_eq!(
            count(
                &storage,
                "SELECT COUNT(*) FROM remote_session_sync WHERE session_id = ?1",
                &id
            ),
            0
        );
    }

    #[tokio::test]
    async fn other_sessions_are_untouched_by_a_delete() {
        let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
        let doomed = session_with_events(&storage, 4).await;
        let kept = session_with_events(&storage, 6).await;
        add_cost_rows(&storage, &doomed);
        add_cost_rows(&storage, &kept);
        let before_events = storage
            .load_session_stream(&kept, None, None)
            .await
            .unwrap();
        let before_history = storage.get_history(&kept).await.unwrap();

        storage.delete_session(&doomed).await.unwrap();

        let after_events = storage
            .load_session_stream(&kept, None, None)
            .await
            .unwrap();
        let ids = |events: &[DurableEvent]| -> Vec<(String, i64, i64)> {
            events
                .iter()
                .map(|e| (e.event_id.clone(), e.stream_seq, e.session_seq))
                .collect()
        };
        assert_eq!(ids(&after_events), ids(&before_events));
        assert_eq!(after_events.len(), 8, "six events and two cost rows");
        let after_history = storage.get_history(&kept).await.unwrap();
        assert_eq!(after_history.len(), before_history.len());
        assert_eq!(after_history[0].id, before_history[0].id);
        assert_eq!(cost_rows(&storage, &kept), 2);
    }

    #[tokio::test]
    async fn recreated_session_id_starts_with_an_empty_journal() {
        let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
        let id = session_with_events(&storage, 30).await;
        storage.delete_session(&id).await.unwrap();
        {
            let conn = storage.conn_for_test();
            let conn = conn.lock();
            conn.execute(
                "INSERT INTO sessions (public_id, created_at, updated_at) \
                 VALUES (?1, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
                [&id],
            )
            .unwrap();
        }
        let mut event = new_durable(&id, AgentEventKind::Cancelled);
        event.session_seq = Some(1);
        storage.append_durable(&event).await.unwrap();
        let stream = storage.load_session_stream(&id, None, None).await.unwrap();
        assert_eq!(stream.len(), 1);
        assert_eq!(stream[0].session_seq, 1);
        assert_eq!(storage.max_session_seq(&id).await.unwrap(), 1);
    }

    #[tokio::test]
    async fn failed_delete_keeps_the_session() {
        let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
        let id = session_with_events(&storage, 10).await;
        storage.set_profile_binding(&id, "profile-1").await.unwrap();
        fail_journal_deletes(&storage);

        let err = storage.delete_session(&id).await.unwrap_err();
        assert!(matches!(err, SessionError::Database(_)), "{err:?}");

        assert!(storage.get_session(&id).await.unwrap().is_some());
        assert_eq!(storage.get_history(&id).await.unwrap().len(), 1);
        assert_eq!(
            storage
                .load_session_stream(&id, None, None)
                .await
                .unwrap()
                .len(),
            10
        );
        assert_eq!(
            count(
                &storage,
                "SELECT COUNT(*) FROM profile_bindings WHERE session_id = ?1",
                &id
            ),
            1
        );
    }

    #[tokio::test]
    async fn unknown_session_id_is_not_found() {
        let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
        let kept = session_with_events(&storage, 3).await;
        // Events of an id that has no session row are left alone as well.
        storage
            .append_durable(&new_durable("ghost", AgentEventKind::Cancelled))
            .await
            .unwrap();
        let err = storage.delete_session("ghost").await.unwrap_err();
        assert!(
            matches!(&err, SessionError::SessionNotFound(id) if id == "ghost"),
            "{err:?}"
        );
        assert_eq!(
            storage
                .load_session_stream("ghost", None, None)
                .await
                .unwrap()
                .len(),
            1
        );
        assert_eq!(storage.get_history(&kept).await.unwrap().len(), 1);
        assert_eq!(
            storage
                .load_session_stream(&kept, None, None)
                .await
                .unwrap()
                .len(),
            3
        );
    }

    #[tokio::test]
    async fn deleted_sessions_selection_disappears() {
        let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
        let id = storage
            .create_session(None, Some("/w".into()), None, None)
            .await
            .unwrap()
            .public_id;
        storage
            .append_durable(&new_durable(
                &id,
                AgentEventKind::ProviderChanged {
                    provider: "p".into(),
                    model: "m".into(),
                    config_id: 1,
                    context_limit: None,
                    provider_node_id: None,
                    model_id: None,
                    compact_at: None,
                },
            ))
            .await
            .unwrap();
        let view: &dyn ViewStore = &storage;
        assert_eq!(
            view.get_recent_models_view(10)
                .await
                .unwrap()
                .by_workspace
                .len(),
            1
        );
        storage.delete_session(&id).await.unwrap();
        assert!(
            view.get_recent_models_view(10)
                .await
                .unwrap()
                .by_workspace
                .is_empty()
        );
    }

    /// A bookmarked remote session with relayed events and all sync state.
    async fn attached_remote(storage: &SqliteStorage, session: &str, events: i64) {
        storage
            .save_remote_session_bookmark(&bookmark(session))
            .await
            .unwrap();
        for seq in 1..=events {
            assert!(relay(storage, session, seq).await);
        }
        storage
            .advance_remote_sync_cursor(session, "node-a", events, true)
            .await
            .unwrap();
        storage
            .add_remote_coverage(session, "node-a", 1, events)
            .await
            .unwrap();
        storage
            .set_remote_history_epoch(session, "node-a", 3)
            .await
            .unwrap();
        storage
            .set_profile_binding(session, "profile-1")
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn dismissed_remote_session_leaves_no_local_copy() {
        let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
        attached_remote(&storage, "rem", 100).await;
        let other = session_with_events(&storage, 2).await;

        assert_eq!(
            storage.remove_remote_session_bookmark("rem").await.unwrap(),
            querymt_agent_core::session::store::RemoteCopyRemoval::Removed
        );
        assert_eq!(
            storage.remove_remote_session_bookmark("rem").await.unwrap(),
            querymt_agent_core::session::store::RemoteCopyRemoval::NothingStored,
            "nothing is left to remove"
        );

        assert!(
            storage
                .load_session_stream("rem", None, None)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(
            storage
                .get_remote_session_bookmark("rem")
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(
            storage.remote_sync_cursor("rem", "node-a").await.unwrap(),
            None
        );
        assert!(
            storage
                .remote_coverage("rem", "node-a")
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            storage.remote_history_epoch("rem", "node-a").await.unwrap(),
            None
        );
        assert_eq!(storage.history_epoch("rem").await.unwrap(), 0);
        assert_eq!(
            count(
                &storage,
                "SELECT COUNT(*) FROM profile_bindings WHERE session_id = ?1",
                "rem"
            ),
            0
        );
        assert_eq!(
            storage
                .load_session_stream(&other, None, None)
                .await
                .unwrap()
                .len(),
            2
        );
    }

    #[tokio::test]
    async fn attaching_again_transfers_the_history_again() {
        let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
        attached_remote(&storage, "rem", 5).await;
        storage.remove_remote_session_bookmark("rem").await.unwrap();

        storage
            .save_remote_session_bookmark(&bookmark("rem"))
            .await
            .unwrap();
        assert_eq!(
            storage.remote_sync_cursor("rem", "node-a").await.unwrap(),
            None,
            "sync progress starts from zero"
        );
        assert_eq!(
            storage.latest_source_seq("rem", "node-a").await.unwrap(),
            None
        );
        for seq in 1..=5 {
            assert!(relay(&storage, "rem", seq).await, "event {seq} is stored");
        }
        assert!(!relay(&storage, "rem", 5).await, "and only once");
        assert_eq!(
            storage
                .load_session_stream("rem", None, None)
                .await
                .unwrap()
                .len(),
            5
        );
    }

    #[tokio::test]
    async fn removing_a_bookmark_keeps_a_local_sessions_history() {
        let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
        let id = session_with_events(&storage, 50).await;
        storage
            .save_remote_session_bookmark(&bookmark(&id))
            .await
            .unwrap();
        let before = storage.get_history(&id).await.unwrap();

        assert_eq!(
            storage.remove_remote_session_bookmark(&id).await.unwrap(),
            querymt_agent_core::session::store::RemoteCopyRemoval::LocalSessionKept
        );

        assert!(
            storage
                .get_remote_session_bookmark(&id)
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(
            storage
                .load_session_stream(&id, None, None)
                .await
                .unwrap()
                .len(),
            50
        );
        let after = storage.get_history(&id).await.unwrap();
        assert_eq!(after.len(), before.len());
        assert_eq!(after[0].id, before[0].id);
    }

    #[tokio::test]
    async fn failed_dismissal_keeps_the_bookmark() {
        let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
        attached_remote(&storage, "rem", 20).await;
        fail_journal_deletes(&storage);

        let err = storage
            .remove_remote_session_bookmark("rem")
            .await
            .unwrap_err();
        assert!(matches!(err, SessionError::Database(_)), "{err:?}");

        assert!(
            storage
                .get_remote_session_bookmark("rem")
                .await
                .unwrap()
                .is_some()
        );
        assert_eq!(
            storage
                .load_session_stream("rem", None, None)
                .await
                .unwrap()
                .len(),
            20
        );
        assert_eq!(
            storage.remote_sync_cursor("rem", "node-a").await.unwrap(),
            Some(20)
        );
    }
}

/// Shared content in parts, events and forks (`session-storage-footprint`).
mod content_sharing {
    use super::*;
    use querymt::ToolCall;
    use querymt::chat::{FunctionTool, Tool, ToolResultPart};
    use querymt_agent_core::session::domain::ForkOrigin;
    use querymt_agent_core::session::error::SessionError;

    /// ASCII text of `len` bytes that starts with `tag`.
    fn long_text(tag: &str, len: usize) -> String {
        let mut text = format!("{tag} ");
        while text.len() < len {
            text.push_str("lorem ipsum dolor ");
        }
        text.truncate(len);
        text
    }

    async fn storage() -> SqliteStorage {
        SqliteStorage::connect(":memory:".into()).await.unwrap()
    }

    fn scalar(storage: &SqliteStorage, sql: &str, arg: &str) -> i64 {
        let conn = storage.conn_for_test();
        let conn = conn.lock();
        conn.query_row(sql, [arg], |r| r.get(0)).unwrap()
    }

    /// Shared entries whose content is exactly `text`.
    fn blob_copies(storage: &SqliteStorage, text: &str) -> i64 {
        scalar(
            storage,
            "SELECT COUNT(*) FROM content_blobs WHERE content = ?1",
            text,
        )
    }

    /// Parts and events that hold `marker` in their own text.
    fn inline_rows(storage: &SqliteStorage, marker: &str) -> i64 {
        scalar(
            storage,
            "SELECT (SELECT COUNT(*) FROM message_parts WHERE instr(content_json, ?1) > 0) \
                  + (SELECT COUNT(*) FROM event_journal WHERE instr(payload_json, ?1) > 0)",
            marker,
        )
    }

    fn blob_total(storage: &SqliteStorage) -> i64 {
        scalar(
            storage,
            "SELECT COUNT(*) FROM content_blobs WHERE ?1 = ?1",
            "x",
        )
    }

    async fn assert_store_is_consistent(storage: &SqliteStorage) {
        assert_eq!(
            storage.verify_content_store().await.unwrap(),
            Vec::<String>::new()
        );
    }

    async fn emit(storage: &SqliteStorage, session: &str, kind: AgentEventKind) {
        storage
            .append_durable(&new_durable(session, kind))
            .await
            .unwrap();
    }

    fn tool_use(call_id: &str, arguments: &str) -> MessagePart {
        MessagePart::ToolUse(ToolCall {
            id: call_id.into(),
            call_type: "function".into(),
            function: querymt::FunctionCall {
                name: "read".into(),
                arguments: arguments.into(),
            },
        })
    }

    fn tool_result(call_id: &str, arguments: Option<&str>, result: &str) -> MessagePart {
        MessagePart::ToolResult {
            call_id: call_id.into(),
            content: vec![ToolResultPart::text(result)],
            is_error: false,
            tool_name: Some("read".into()),
            tool_arguments: arguments.map(str::to_string),
            compacted_at: None,
        }
    }

    fn tool(n: usize, description: &str) -> Tool {
        Tool {
            tool_type: "function".into(),
            function: FunctionTool {
                name: format!("tool_{n:02}"),
                description: description.to_string(),
                parameters: serde_json::json!({
                    "type": "object",
                    "properties": {"path": {"type": "string"}},
                }),
                strict: None,
            },
        }
    }

    fn tools(count: usize) -> Vec<Tool> {
        (0..count).map(|n| tool(n, &format!("tool {n}"))).collect()
    }

    fn tools_available(tools: &[Tool]) -> AgentEventKind {
        AgentEventKind::ToolsAvailable {
            tools: tools.to_vec(),
            tools_hash: querymt_agent_core::hash::RapidHash::new(b"tools"),
        }
    }

    async fn store_tool_list(storage: &SqliteStorage, session: &str, tools: Vec<Tool>) {
        storage
            .add_message(
                session,
                stored_message(
                    session,
                    &format!("baseline-{session}"),
                    ChatRole::User,
                    vec![MessagePart::ToolBaseline {
                        tools,
                        origin: "p/m".into(),
                    }],
                    1,
                ),
            )
            .await
            .unwrap();
    }

    async fn stored_tools(storage: &SqliteStorage, session: &str) -> Vec<Tool> {
        for message in storage.get_history(session).await.unwrap() {
            for part in message.parts {
                if let MessagePart::ToolBaseline { tools, .. } = part {
                    return tools;
                }
            }
        }
        panic!("no tool list stored for {session}");
    }

    #[tokio::test]
    async fn tool_call_content_is_shared_between_parts_and_events() {
        let storage = storage().await;
        let session = new_session_id(&storage).await;
        let arguments =
            serde_json::to_string(&serde_json::json!({"note": long_text("ARGSMARK", 4096)}))
                .unwrap();
        let result = long_text("RESULTMARK", 100 * 1024);
        storage
            .add_message(
                &session,
                stored_message(
                    &session,
                    "call-msg",
                    ChatRole::Assistant,
                    vec![tool_use("c1", &arguments)],
                    1,
                ),
            )
            .await
            .unwrap();
        storage
            .add_message(
                &session,
                stored_message(
                    &session,
                    "result-msg",
                    ChatRole::User,
                    vec![tool_result("c1", Some(&arguments), &result)],
                    2,
                ),
            )
            .await
            .unwrap();
        emit(
            &storage,
            &session,
            AgentEventKind::ToolCallStart {
                tool_call_id: "c1".into(),
                tool_name: "read".into(),
                arguments: arguments.clone(),
            },
        )
        .await;
        emit(
            &storage,
            &session,
            AgentEventKind::ToolCallEnd {
                tool_call_id: "c1".into(),
                tool_name: "read".into(),
                is_error: false,
                result: result.clone(),
                image_preview: None,
            },
        )
        .await;

        assert_eq!(blob_copies(&storage, &arguments), 1);
        assert_eq!(blob_copies(&storage, &result), 1);
        assert_eq!(inline_rows(&storage, "ARGSMARK"), 0);
        assert_eq!(inline_rows(&storage, "RESULTMARK"), 0);
        assert_store_is_consistent(&storage).await;

        // Both read back unchanged.
        let history = storage.get_history(&session).await.unwrap();
        match &history[0].parts[0] {
            MessagePart::ToolUse(call) => assert_eq!(call.function.arguments, arguments),
            other => panic!("{other:?}"),
        }
        match &history[1].parts[0] {
            MessagePart::ToolResult {
                content,
                tool_arguments,
                ..
            } => {
                assert_eq!(tool_arguments.as_deref(), Some(arguments.as_str()));
                assert_eq!(content, &vec![ToolResultPart::text(result.as_str())]);
            }
            other => panic!("{other:?}"),
        }
        let events = storage
            .load_session_stream(&session, None, None)
            .await
            .unwrap();
        assert!(matches!(&events[0].kind,
            AgentEventKind::ToolCallStart { arguments: a, .. } if *a == arguments));
        assert!(matches!(&events[1].kind,
            AgentEventKind::ToolCallEnd { result: r, .. } if *r == result));
    }

    #[tokio::test]
    async fn differently_written_arguments_are_stored_separately() {
        let storage = storage().await;
        let session = new_session_id(&storage).await;
        let value = serde_json::json!({"note": long_text("ARGSMARK", 4096)});
        let indented = serde_json::to_string_pretty(&value).unwrap();
        let compact = serde_json::to_string(&value).unwrap();
        assert_ne!(indented, compact);
        storage
            .add_message(
                &session,
                stored_message(
                    &session,
                    "call-msg",
                    ChatRole::Assistant,
                    vec![tool_use("c1", &indented)],
                    1,
                ),
            )
            .await
            .unwrap();
        emit(
            &storage,
            &session,
            AgentEventKind::ToolCallStart {
                tool_call_id: "c1".into(),
                tool_name: "read".into(),
                arguments: compact.clone(),
            },
        )
        .await;
        assert_eq!(blob_copies(&storage, &indented), 1);
        assert_eq!(blob_copies(&storage, &compact), 1);
        let history = storage.get_history(&session).await.unwrap();
        match &history[0].parts[0] {
            MessagePart::ToolUse(call) => assert_eq!(call.function.arguments, indented),
            other => panic!("{other:?}"),
        }
        let events = storage
            .load_session_stream(&session, None, None)
            .await
            .unwrap();
        assert!(matches!(&events[0].kind,
            AgentEventKind::ToolCallStart { arguments: a, .. } if *a == compact));
        assert_store_is_consistent(&storage).await;
    }

    #[tokio::test]
    async fn assistant_reply_is_shared_between_its_part_and_its_event() {
        let storage = storage().await;
        let session = new_session_id(&storage).await;
        let reply = long_text("REPLYMARK", 8 * 1024);
        storage
            .add_message(
                &session,
                stored_message(
                    &session,
                    "a1",
                    ChatRole::Assistant,
                    vec![MessagePart::Text {
                        content: reply.clone(),
                    }],
                    1,
                ),
            )
            .await
            .unwrap();
        emit(
            &storage,
            &session,
            AgentEventKind::AssistantMessageStored {
                content: reply.clone(),
                thinking: None,
                reasoning_parts: Vec::new(),
                message_id: Some("a1".into()),
            },
        )
        .await;
        assert_eq!(blob_copies(&storage, &reply), 1);
        assert_eq!(blob_total(&storage), 1);
        assert_eq!(inline_rows(&storage, "REPLYMARK"), 0);
        assert_store_is_consistent(&storage).await;
    }

    /// Source session: prompt, an assistant reply with its event, and `results`
    /// tool results of `size` bytes each (distinct texts).
    async fn source_with_results(
        storage: &SqliteStorage,
        results: usize,
        size: usize,
    ) -> (String, Vec<String>) {
        let session = new_session_id(storage).await;
        let mut messages = vec![prompt_message(&session, "p1", "hello", 1)];
        let mut texts = Vec::new();
        for n in 0..results {
            let text = long_text(&format!("RESULT{n}MARK"), size);
            messages.push(stored_message(
                &session,
                &format!("r{n}"),
                ChatRole::User,
                vec![tool_result(&format!("call-{n}"), None, &text)],
                2 + n as i64,
            ));
            texts.push(text);
        }
        let reply = long_text("REPLYMARK", 4096);
        messages.push(stored_message(
            &session,
            "last",
            ChatRole::Assistant,
            vec![MessagePart::Text {
                content: reply.clone(),
            }],
            100,
        ));
        store_all(storage, &session, messages).await;
        emit(
            storage,
            &session,
            AgentEventKind::AssistantMessageStored {
                content: reply,
                thinking: None,
                reasoning_parts: Vec::new(),
                message_id: Some("last".into()),
            },
        )
        .await;
        (session, texts)
    }

    fn file_size(path: &std::path::Path) -> u64 {
        std::fs::metadata(path).unwrap().len()
    }

    #[tokio::test]
    async fn fork_adds_no_content_copy() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fork.db");
        let storage = SqliteStorage::connect(path.clone()).await.unwrap();
        let (source, _) = source_with_results(&storage, 10, 1024 * 1024).await;
        let checkpoint = |storage: &SqliteStorage| {
            let conn = storage.conn_for_test();
            let conn = conn.lock();
            conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
                .unwrap();
        };
        checkpoint(&storage);
        let before = file_size(&path);
        let blobs_before = storage.content_store_stats().await.unwrap();

        let fork = storage
            .fork_session(&source, "last", ForkOrigin::User)
            .await
            .unwrap();

        checkpoint(&storage);
        let grown = file_size(&path).saturating_sub(before);
        assert!(grown < 1024 * 1024, "the file grew by {grown} bytes");
        let blobs_after = storage.content_store_stats().await.unwrap();
        assert_eq!(blobs_after.entries, blobs_before.entries);
        assert_eq!(blobs_after.bytes, blobs_before.bytes);
        assert!(blobs_after.references > blobs_before.references);

        let parts = |history: Vec<AgentMessage>| -> Vec<Vec<MessagePart>> {
            history.into_iter().map(|m| m.parts).collect()
        };
        assert_eq!(
            parts(storage.get_history(&fork).await.unwrap()),
            parts(storage.get_history(&source).await.unwrap())
        );
        assert_store_is_consistent(&storage).await;
    }

    #[tokio::test]
    async fn deleting_the_source_keeps_the_fork_readable() {
        let storage = storage().await;
        let (source, texts) = source_with_results(&storage, 3, 4096).await;
        let fork = storage
            .fork_session(&source, "last", ForkOrigin::User)
            .await
            .unwrap();
        let history = storage.get_history(&fork).await.unwrap();
        let events = storage
            .load_session_stream(&fork, None, None)
            .await
            .unwrap();
        assert_eq!(events.len(), 1);

        storage.delete_session(&source).await.unwrap();

        let after = storage.get_history(&fork).await.unwrap();
        assert_eq!(after.len(), history.len());
        for (a, b) in after.iter().zip(&history) {
            assert_eq!(a.parts, b.parts);
        }
        let after_events = storage
            .load_session_stream(&fork, None, None)
            .await
            .unwrap();
        assert_eq!(after_events.len(), 1);
        assert_eq!(
            format!("{:?}", after_events[0].kind),
            format!("{:?}", events[0].kind)
        );
        for text in &texts {
            assert_eq!(blob_copies(&storage, text), 1, "kept for the fork");
        }
        assert_store_is_consistent(&storage).await;
    }

    #[tokio::test]
    async fn marking_results_compacted_in_a_fork_leaves_the_source_unchanged() {
        let storage = storage().await;
        let (source, texts) = source_with_results(&storage, 2, 4096).await;
        let fork = storage
            .fork_session(&source, "last", ForkOrigin::User)
            .await
            .unwrap();
        let marked = storage
            .mark_tool_results_compacted(&fork, &["call-0".to_string()])
            .await
            .unwrap();
        assert_eq!(marked, 1);

        let result_of = |history: &[AgentMessage], call: &str| {
            history
                .iter()
                .flat_map(|m| m.parts.iter())
                .find_map(|part| match part {
                    MessagePart::ToolResult {
                        call_id,
                        content,
                        compacted_at,
                        ..
                    } if call_id == call => Some((content.clone(), *compacted_at)),
                    _ => None,
                })
                .unwrap()
        };
        let source_history = storage.get_history(&source).await.unwrap();
        let fork_history = storage.get_history(&fork).await.unwrap();
        let (source_content, source_mark) = result_of(&source_history, "call-0");
        let (fork_content, fork_mark) = result_of(&fork_history, "call-0");
        assert_eq!(source_mark, None);
        assert!(fork_mark.is_some());
        assert_eq!(
            source_content,
            vec![ToolResultPart::text(texts[0].as_str())]
        );
        assert_eq!(fork_content, source_content);
        assert_store_is_consistent(&storage).await;
    }

    /// Writes a database with shared content to `QMT_REPORT_DB` for a manual
    /// run of the `storage_report` example (task 7.6). Gated, writes nothing
    /// otherwise.
    #[tokio::test]
    async fn report_fixture_database() {
        let Ok(path) = std::env::var("QMT_REPORT_DB") else {
            return;
        };
        let storage = SqliteStorage::connect(path.into()).await.unwrap();
        let (source, _) = source_with_results(&storage, 3, 8192).await;
        storage
            .fork_session(&source, "last", ForkOrigin::User)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn two_sessions_with_the_same_tools_share_their_definitions() {
        let storage = storage().await;
        let a = new_session_id(&storage).await;
        let b = new_session_id(&storage).await;
        store_tool_list(&storage, &a, tools(30)).await;
        store_tool_list(&storage, &b, tools(30)).await;
        assert_eq!(blob_total(&storage), 30);
        assert_eq!(stored_tools(&storage, &a).await, tools(30));
        assert_eq!(stored_tools(&storage, &b).await, tools(30));
        assert_store_is_consistent(&storage).await;
    }

    #[tokio::test]
    async fn a_changed_definition_is_stored_separately() {
        let storage = storage().await;
        let a = new_session_id(&storage).await;
        let b = new_session_id(&storage).await;
        let mut changed = tools(30);
        changed[7] = tool(7, "a different description");
        store_tool_list(&storage, &a, tools(30)).await;
        store_tool_list(&storage, &b, changed.clone()).await;
        assert_eq!(blob_total(&storage), 31);
        assert_eq!(stored_tools(&storage, &a).await, tools(30));
        assert_eq!(stored_tools(&storage, &b).await, changed);
        assert_store_is_consistent(&storage).await;
    }

    #[tokio::test]
    async fn reloading_a_session_stores_no_further_definitions() {
        let storage = storage().await;
        let session = new_session_id(&storage).await;
        for _ in 0..5 {
            emit(&storage, &session, tools_available(&tools(30))).await;
        }
        assert_eq!(blob_total(&storage), 30);
        let events = storage
            .load_session_stream(&session, None, None)
            .await
            .unwrap();
        assert_eq!(events.len(), 5);
        for event in events {
            match event.kind {
                AgentEventKind::ToolsAvailable { tools: read, .. } => {
                    assert_eq!(read, tools(30));
                }
                other => panic!("{other:?}"),
            }
        }
        assert_store_is_consistent(&storage).await;
    }

    #[tokio::test]
    async fn tool_list_and_tools_available_event_share_definitions() {
        let storage = storage().await;
        let session = new_session_id(&storage).await;
        store_tool_list(&storage, &session, tools(30)).await;
        emit(&storage, &session, tools_available(&tools(30))).await;
        assert_eq!(blob_total(&storage), 30);
        assert_store_is_consistent(&storage).await;
    }

    #[tokio::test]
    async fn last_reference_removes_the_content() {
        let storage = storage().await;
        let session = new_session_id(&storage).await;
        let result = long_text("RESULTMARK", 100 * 1024);
        storage
            .add_message(
                &session,
                stored_message(
                    &session,
                    "r1",
                    ChatRole::User,
                    vec![tool_result("c1", None, &result)],
                    1,
                ),
            )
            .await
            .unwrap();
        emit(
            &storage,
            &session,
            AgentEventKind::ToolCallEnd {
                tool_call_id: "c1".into(),
                tool_name: "read".into(),
                is_error: false,
                result: result.clone(),
                image_preview: None,
            },
        )
        .await;
        assert_eq!(blob_copies(&storage, &result), 1);
        storage.delete_session(&session).await.unwrap();
        assert_eq!(blob_copies(&storage, &result), 0);
        assert_eq!(blob_total(&storage), 0);
        assert_store_is_consistent(&storage).await;
    }

    #[tokio::test]
    async fn content_with_a_remaining_reference_is_kept() {
        let storage = storage().await;
        let (source, texts) = source_with_results(&storage, 2, 4096).await;
        let fork = storage
            .fork_session(&source, "last", ForkOrigin::User)
            .await
            .unwrap();
        // Rewind the source past both tool results.
        storage.delete_messages_after(&source, "r0").await.unwrap();
        let ids: Vec<String> = storage
            .get_history(&source)
            .await
            .unwrap()
            .into_iter()
            .map(|m| m.id)
            .collect();
        assert_eq!(ids, vec!["p1".to_string()]);

        let history = storage.get_history(&fork).await.unwrap();
        for text in &texts {
            assert_eq!(blob_copies(&storage, text), 1);
            assert!(history.iter().flat_map(|m| &m.parts).any(|part| matches!(
                part,
                MessagePart::ToolResult { content, .. }
                    if content == &vec![ToolResultPart::text(text.as_str())]
            )));
        }
        assert_store_is_consistent(&storage).await;
    }

    /// Rows written before the content store (ids up to the conversion
    /// target, not yet converted) hold plain text. A string in them that
    /// starts with `U+001E`, or has the form of a reference, reads back as
    /// written, before conversion and in a fork of the session.
    #[tokio::test]
    async fn unconverted_rows_read_back_exactly() {
        let storage = storage().await;
        let session = new_session_id(&storage).await;
        // `jq --seq` output starts with U+001E; the second looks like a reference.
        let record = "\u{1e}{\"a\":1}".to_string();
        let lookalike = "\u{1e}qmt-blob:1".to_string();
        store_all(
            &storage,
            &session,
            vec![
                prompt_message(&session, "p1", &record, 1),
                stored_message(
                    &session,
                    "r1",
                    ChatRole::User,
                    vec![tool_result("c1", None, &lookalike)],
                    2,
                ),
                stored_message(
                    &session,
                    "last",
                    ChatRole::Assistant,
                    vec![MessagePart::Text {
                        content: lookalike.clone(),
                    }],
                    3,
                ),
            ],
        )
        .await;
        let event = AgentEventKind::AssistantMessageStored {
            content: record.clone(),
            thinking: Some(lookalike.clone()),
            reasoning_parts: Vec::new(),
            message_id: Some("last".into()),
        };
        emit(&storage, &session, event.clone()).await;
        let expected_history = storage.get_history(&session).await.unwrap();
        let expected_prompts = storage.get_user_prompts(&session, None).await.unwrap();

        // Make every row look like it was written by the previous version:
        // plain serde text, no links, at or below the conversion target.
        {
            let conn = storage.conn_for_test();
            let conn = conn.lock();
            let parts: Vec<(i64, String)> = conn
                .prepare("SELECT id, content_json FROM message_parts")
                .unwrap()
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap();
            assert!(
                parts
                    .iter()
                    .any(|(_, text)| text.contains("\\u001e\\u001e"))
            );
            for message in &expected_history {
                for (n, part) in message.parts.iter().enumerate() {
                    conn.execute(
                        "UPDATE message_parts SET content_json = ?1 \
                         WHERE sort_order = ?2 AND message_id = \
                           (SELECT id FROM messages WHERE public_id = ?3)",
                        rusqlite::params![
                            serde_json::to_string(part).unwrap(),
                            n as i64,
                            message.id
                        ],
                    )
                    .unwrap();
                }
            }
            conn.execute(
                "UPDATE event_journal SET payload_json = ?1",
                [serde_json::to_string(&event).unwrap()],
            )
            .unwrap();
            conn.execute_batch(
                "DELETE FROM message_part_blobs; DELETE FROM event_blobs;
                 UPDATE storage_maintenance SET value = (SELECT MAX(id) FROM message_parts)
                     WHERE key = 'parts_target';
                 UPDATE storage_maintenance SET value = (SELECT MAX(stream_seq) FROM event_journal)
                     WHERE key = 'events_target';",
            )
            .unwrap();
        }
        // A blob with id 1 exists, so a misread reference would resolve.
        let filler = long_text("FILLERMARK", 1024);
        let other = new_session_id(&storage).await;
        store_all(
            &storage,
            &other,
            vec![prompt_message(&other, "o1", &filler, 1)],
        )
        .await;
        assert_store_is_consistent(&storage).await;

        let parts = |history: &[AgentMessage]| -> Vec<Vec<MessagePart>> {
            history.iter().map(|m| m.parts.clone()).collect()
        };
        let history = storage.get_history(&session).await.unwrap();
        assert_eq!(parts(&history), parts(&expected_history));
        let prompts = storage.get_user_prompts(&session, None).await.unwrap();
        assert_eq!(
            format!(
                "{:?}",
                prompts.iter().map(|p| &p.blocks).collect::<Vec<_>>()
            ),
            format!(
                "{:?}",
                expected_prompts
                    .iter()
                    .map(|p| &p.blocks)
                    .collect::<Vec<_>>()
            )
        );
        let events = storage
            .load_session_stream(&session, None, None)
            .await
            .unwrap();
        assert_eq!(format!("{:?}", events[0].kind), format!("{event:?}"));

        // The fork's copies sit above the target: they are stored in the
        // escaped form and still read back as written.
        let fork = storage
            .fork_session(&session, "last", ForkOrigin::User)
            .await
            .unwrap();
        assert_eq!(
            parts(&storage.get_history(&fork).await.unwrap()),
            parts(&expected_history)
        );
        let fork_events = storage
            .load_session_stream(&fork, None, None)
            .await
            .unwrap();
        match &fork_events[0].kind {
            AgentEventKind::AssistantMessageStored {
                content, thinking, ..
            } => {
                assert_eq!(content, &record);
                assert_eq!(thinking.as_deref(), Some(lookalike.as_str()));
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(
            parts(&storage.get_history(&session).await.unwrap()),
            parts(&expected_history)
        );
        assert_store_is_consistent(&storage).await;
    }

    /// A released database records `0046` without `0045`. Opened without
    /// migrations (read-only tools) it has no content store, and its rows read
    /// as plain text; the next migrating open adds the store, and the same rows
    /// still read back unchanged.
    #[tokio::test]
    async fn database_without_the_content_store_reads_and_upgrades() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("released.db");
        let record = "\u{1e}{\"a\":1}".to_string();
        let session;
        let expected_parts;
        {
            let storage = SqliteStorage::connect(path.clone()).await.unwrap();
            session = new_session_id(&storage).await;
            store_all(
                &storage,
                &session,
                vec![prompt_message(&session, "p1", &record, 1)],
            )
            .await;
            emit(
                &storage,
                &session,
                AgentEventKind::AssistantMessageStored {
                    content: record.clone(),
                    thinking: None,
                    reasoning_parts: Vec::new(),
                    message_id: None,
                },
            )
            .await;
            expected_parts = storage.get_history(&session).await.unwrap()[0]
                .parts
                .clone();
            // Back to the released shape: plain rows, no content store.
            let conn = storage.conn_for_test();
            let conn = conn.lock();
            let part: String = conn
                .query_row("SELECT content_json FROM message_parts", [], |r| r.get(0))
                .unwrap();
            let event: String = conn
                .query_row("SELECT payload_json FROM event_journal", [], |r| r.get(0))
                .unwrap();
            let unescape = |text: &str| text.replace("\\u001e\\u001e", "\\u001e");
            conn.execute(
                "UPDATE message_parts SET content_json = ?1",
                [unescape(&part)],
            )
            .unwrap();
            conn.execute(
                "UPDATE event_journal SET payload_json = ?1",
                [unescape(&event)],
            )
            .unwrap();
            conn.execute_batch(
                "DROP TABLE message_part_blobs; DROP TABLE event_blobs;
                 DROP TABLE content_blobs; DROP TABLE storage_maintenance;
                 DELETE FROM schema_migrations WHERE version = '0045_content_store';",
            )
            .unwrap();
        }
        let check = |history: Vec<AgentMessage>, events: Vec<DurableEvent>| {
            assert_eq!(history[0].parts, expected_parts);
            match &events[0].kind {
                AgentEventKind::AssistantMessageStored { content, .. } => {
                    assert_eq!(content, &record)
                }
                other => panic!("{other:?}"),
            }
        };
        {
            let storage = SqliteStorage::connect_with_options(path.clone(), false)
                .await
                .unwrap();
            check(
                storage.get_history(&session).await.unwrap(),
                storage
                    .load_session_stream(&session, None, None)
                    .await
                    .unwrap(),
            );
            assert_eq!(
                storage
                    .get_user_prompts(&session, None)
                    .await
                    .unwrap()
                    .len(),
                1
            );
            let (preview, _) = storage.preview_tail(&session).await.unwrap().unwrap();
            assert_eq!(preview.len(), 1);
        }
        let storage = SqliteStorage::connect(path.clone()).await.unwrap();
        check(
            storage.get_history(&session).await.unwrap(),
            storage
                .load_session_stream(&session, None, None)
                .await
                .unwrap(),
        );
        assert_store_is_consistent(&storage).await;
    }

    /// The 2 MiB budget of `preview_tail` counts the shared content that the
    /// read resolves into each event, not only the short stored text.
    #[tokio::test]
    async fn preview_tail_budget_counts_shared_content() {
        let storage = storage().await;
        let session = new_session_id(&storage).await;
        for n in 0..3 {
            emit(
                &storage,
                &session,
                AgentEventKind::AssistantMessageStored {
                    content: long_text(&format!("PREVIEW{n}MARK"), 1024 * 1024),
                    thinking: None,
                    reasoning_parts: Vec::new(),
                    message_id: None,
                },
            )
            .await;
        }
        let (events, _) = storage.preview_tail(&session).await.unwrap().unwrap();
        let bytes: usize = events
            .iter()
            .map(|event| serde_json::to_string(&event.kind).unwrap().len())
            .sum();
        assert_eq!(events.len(), 1, "{bytes} bytes read");
        assert!(bytes <= 2 * 1024 * 1024);
    }

    /// `provider` and `model` are read in SQL by the recent-models query, so
    /// they stay inline whatever their length.
    #[tokio::test]
    async fn provider_and_model_stay_inline() {
        let storage = storage().await;
        let session = new_session_id(&storage).await;
        let model = long_text("MODELMARK", 300);
        let provider = format!("\u{1e}{}", long_text("PROVIDERMARK", 40));
        let kind = AgentEventKind::ProviderChanged {
            provider: provider.clone(),
            model: model.clone(),
            config_id: 1,
            context_limit: None,
            provider_node_id: None,
            model_id: None,
            compact_at: None,
        };
        emit(&storage, &session, kind).await;
        assert_eq!(blob_total(&storage), 0);
        let conn = storage.conn_for_test();
        let conn = conn.lock();
        let (read_provider, read_model): (String, String) = conn
            .query_row(
                "SELECT json_extract(payload_json, '$.data.provider'), \
                        json_extract(payload_json, '$.data.model') FROM event_journal",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(read_provider, provider);
        assert_eq!(read_model, model);
    }

    /// Deletes every shared entry behind the store's back (as corruption
    /// would), keeping the rows that reference them.
    fn drop_all_blobs(storage: &SqliteStorage) {
        let conn = storage.conn_for_test();
        let conn = conn.lock();
        conn.execute_batch(
            "PRAGMA foreign_keys = OFF;
             DELETE FROM content_blobs;
             PRAGMA foreign_keys = ON;",
        )
        .unwrap();
    }

    /// A part whose shared content is missing fails the read with a
    /// serialization error that names the part row.
    #[tokio::test]
    async fn missing_part_content_names_the_part() {
        let storage = storage().await;
        let session = new_session_id(&storage).await;
        let text = long_text("PARTMARK", 1024);
        store_all(
            &storage,
            &session,
            vec![prompt_message(&session, "p1", &text, 1)],
        )
        .await;
        let part_id = scalar(
            &storage,
            "SELECT MAX(id) FROM message_parts WHERE ?1 = ?1",
            "x",
        );
        drop_all_blobs(&storage);
        for err in [
            storage.get_history(&session).await.unwrap_err(),
            storage.get_user_prompts(&session, None).await.unwrap_err(),
        ] {
            assert!(
                matches!(err, SessionError::SerializationFailed { .. }),
                "{err:?}"
            );
            assert!(
                err.to_string().contains(&format!("message part {part_id}")),
                "{err}"
            );
        }
    }

    /// A fork whose copied event lost its shared content fails, naming the
    /// event, and creates no session, instead of dropping the event.
    #[tokio::test]
    async fn fork_fails_on_an_event_with_missing_content() {
        let storage = storage().await;
        let session = new_session_id(&storage).await;
        let text = long_text("FORKMARK", 1024);
        store_all(
            &storage,
            &session,
            vec![stored_message(
                &session,
                "short",
                ChatRole::User,
                vec![MessagePart::Text {
                    content: "hi".into(),
                }],
                1,
            )],
        )
        .await;
        emit(
            &storage,
            &session,
            AgentEventKind::AssistantMessageStored {
                content: text,
                thinking: None,
                reasoning_parts: Vec::new(),
                message_id: Some("short".into()),
            },
        )
        .await;
        let seq = scalar(
            &storage,
            "SELECT MAX(stream_seq) FROM event_journal WHERE ?1 = ?1",
            "x",
        );
        let sessions_before = storage.list_sessions().await.unwrap().len();
        drop_all_blobs(&storage);
        let err = storage
            .fork_session(&session, "short", ForkOrigin::User)
            .await
            .unwrap_err();
        assert!(
            matches!(err, SessionError::SerializationFailed { .. }),
            "{err:?}"
        );
        assert!(
            err.to_string()
                .contains(&format!("event {seq} of session {session}")),
            "{err}"
        );
        assert_eq!(
            storage.list_sessions().await.unwrap().len(),
            sessions_before
        );
    }

    /// Reads of more rows than one decode batch return every event, in
    /// order, with its shared content resolved.
    #[tokio::test]
    async fn long_reads_resolve_every_batch() {
        let storage = storage().await;
        let session = new_session_id(&storage).await;
        let count = 600;
        for n in 0..count {
            emit(
                &storage,
                &session,
                AgentEventKind::AssistantMessageStored {
                    content: long_text(&format!("BATCH{n:04}"), 300),
                    thinking: None,
                    reasoning_parts: Vec::new(),
                    message_id: None,
                },
            )
            .await;
        }
        let check = |events: &[DurableEvent]| {
            assert_eq!(events.len(), count);
            for (n, event) in events.iter().enumerate() {
                match &event.kind {
                    AgentEventKind::AssistantMessageStored { content, .. } => {
                        assert_eq!(content, &long_text(&format!("BATCH{n:04}"), 300))
                    }
                    other => panic!("{other:?}"),
                }
            }
        };
        check(
            &storage
                .load_session_stream(&session, None, None)
                .await
                .unwrap(),
        );
        check(&storage.load_global_stream(None, None).await.unwrap());
        assert_store_is_consistent(&storage).await;
    }

    /// The preview budget counts shared text at its size inside the event's
    /// JSON: a text of quotation marks takes twice its length there.
    #[tokio::test]
    async fn preview_tail_budget_counts_escaped_size() {
        let storage = storage().await;
        let session = new_session_id(&storage).await;
        // 0.7 MiB of quotation marks: 1.4 MiB as a JSON string, so two
        // events exceed the 2 MiB budget although their texts do not.
        for _ in 0..2 {
            emit(
                &storage,
                &session,
                AgentEventKind::AssistantMessageStored {
                    content: "\"".repeat(700 * 1024),
                    thinking: None,
                    reasoning_parts: Vec::new(),
                    message_id: None,
                },
            )
            .await;
        }
        let (events, _) = storage.preview_tail(&session).await.unwrap().unwrap();
        assert_eq!(events.len(), 1);
    }

    /// A blob that one event refers to twice is linked once but expanded
    /// twice, so the budget charges it twice.
    #[tokio::test]
    async fn preview_tail_budget_counts_each_reference() {
        let storage = storage().await;
        let session = new_session_id(&storage).await;
        // 0.6 MiB referenced twice per event: 1.2 MiB read per event, so two
        // events exceed the 2 MiB budget although their blobs do not.
        for n in 0..2 {
            let text = long_text(&format!("TWICE{n}MARK"), 600 * 1024);
            emit(
                &storage,
                &session,
                AgentEventKind::AssistantMessageStored {
                    content: text.clone(),
                    thinking: Some(text),
                    reasoning_parts: Vec::new(),
                    message_id: None,
                },
            )
            .await;
        }
        let (events, _) = storage.preview_tail(&session).await.unwrap().unwrap();
        let bytes: usize = events
            .iter()
            .map(|event| serde_json::to_string(&event.kind).unwrap().len())
            .sum();
        assert_eq!(events.len(), 1, "{bytes} bytes read");
        assert!(bytes <= 2 * 1024 * 1024);
    }
}

/// Conversion of rows written before the content store, and return of free
/// pages (design D7). Tests that control conversion open the database with
/// `connect_without_maintenance_task`.
mod maintenance_tests {
    use super::*;
    use crate::session::sqlite_storage::MaintenanceState;
    use querymt::ToolCall;
    use querymt::chat::{FunctionTool, Tool, ToolResultPart};
    use std::path::Path;
    use std::time::Duration;

    fn long_text(tag: &str, len: usize) -> String {
        let mut text = format!("{tag} ");
        while text.len() < len {
            text.push_str("lorem ipsum dolor ");
        }
        text.truncate(len);
        text
    }

    fn tool(n: usize) -> Tool {
        Tool {
            tool_type: "function".into(),
            function: FunctionTool {
                name: format!("tool_{n:02}"),
                description: format!("tool {n}"),
                parameters: serde_json::json!({"type": "object"}),
                strict: None,
            },
        }
    }

    fn state(storage: &SqliteStorage, key: &str) -> i64 {
        let conn = storage.conn_for_test();
        let conn = conn.lock();
        conn.query_row(
            "SELECT value FROM storage_maintenance WHERE key = ?1",
            [key],
            |r| r.get(0),
        )
        .unwrap()
    }

    fn count(storage: &SqliteStorage, sql: &str) -> i64 {
        let conn = storage.conn_for_test();
        let conn = conn.lock();
        conn.query_row(sql, [], |r| r.get(0)).unwrap()
    }

    fn pragma(storage: &SqliteStorage, name: &str) -> i64 {
        count(storage, &format!("PRAGMA {name}"))
    }

    async fn open(path: &Path) -> SqliteStorage {
        SqliteStorage::connect_without_maintenance_task(path.to_path_buf())
            .await
            .unwrap()
    }

    /// Everything a session reads back: its parts and its event kinds.
    async fn snapshot(storage: &SqliteStorage, sessions: &[String]) -> Vec<String> {
        let mut out = Vec::new();
        for session in sessions {
            for message in storage.get_history(session).await.unwrap() {
                out.push(format!("{} {:?}", message.id, message.parts));
            }
            for event in storage
                .load_session_stream(session, None, None)
                .await
                .unwrap()
            {
                out.push(format!("{:?}", event.kind));
            }
        }
        out
    }

    async fn assert_consistent(storage: &SqliteStorage) {
        assert_eq!(
            storage.verify_content_store().await.unwrap(),
            Vec::<String>::new()
        );
    }

    /// A session with a tool call whose texts occur in a part and an event,
    /// text that starts with `U+001E`, a tool list, and `extra` small
    /// messages and events so that conversion takes several steps.
    async fn fill(storage: &SqliteStorage, extra: usize) -> String {
        let session = new_session_id(storage).await;
        let arguments =
            serde_json::to_string(&serde_json::json!({"note": long_text("ARGS", 4096)})).unwrap();
        let result = long_text("RESULTMARK", 100 * 1024);
        let reply = long_text("REPLY", 8 * 1024);
        let record = "\u{1e}{\"a\":1}".to_string();
        let mut order = 0;
        let mut next = || {
            order += 1;
            order
        };
        let messages = vec![
            prompt_message(&session, "p1", &record, next()),
            stored_message(
                &session,
                "call",
                ChatRole::Assistant,
                vec![MessagePart::ToolUse(ToolCall {
                    id: "c1".into(),
                    call_type: "function".into(),
                    function: querymt::FunctionCall {
                        name: "read".into(),
                        arguments: arguments.clone(),
                    },
                })],
                next(),
            ),
            stored_message(
                &session,
                "result",
                ChatRole::User,
                vec![MessagePart::ToolResult {
                    call_id: "c1".into(),
                    content: vec![ToolResultPart::text(&result)],
                    is_error: false,
                    tool_name: Some("read".into()),
                    tool_arguments: Some(arguments.clone()),
                    compacted_at: None,
                }],
                next(),
            ),
            stored_message(
                &session,
                "reply",
                ChatRole::Assistant,
                vec![
                    MessagePart::Text {
                        content: reply.clone(),
                    },
                    MessagePart::ToolBaseline {
                        tools: (0..5).map(tool).collect(),
                        origin: "p/m".into(),
                    },
                ],
                next(),
            ),
        ];
        store_all(storage, &session, messages).await;
        for n in 0..extra {
            storage
                .add_message(
                    &session,
                    prompt_message(
                        &session,
                        &format!("extra-{n}"),
                        &format!("extra {n}"),
                        next(),
                    ),
                )
                .await
                .unwrap();
        }
        let emit = |kind| async {
            storage
                .append_durable(&new_durable(&session, kind))
                .await
                .unwrap();
        };
        emit(AgentEventKind::AssistantMessageStored {
            content: record.clone(),
            thinking: None,
            reasoning_parts: Vec::new(),
            message_id: Some("p1".into()),
        })
        .await;
        emit(AgentEventKind::ToolCallStart {
            tool_call_id: "c1".into(),
            tool_name: "read".into(),
            arguments: arguments.clone(),
        })
        .await;
        emit(AgentEventKind::ToolCallEnd {
            tool_call_id: "c1".into(),
            tool_name: "read".into(),
            is_error: false,
            result: result.clone(),
            image_preview: None,
        })
        .await;
        emit(AgentEventKind::AssistantMessageStored {
            content: reply.clone(),
            thinking: None,
            reasoning_parts: Vec::new(),
            message_id: Some("reply".into()),
        })
        .await;
        emit(AgentEventKind::ToolsAvailable {
            tools: (0..5).map(tool).collect(),
            tools_hash: querymt_agent_core::hash::RapidHash::new(b"tools"),
        })
        .await;
        for n in 0..extra {
            emit(AgentEventKind::AssistantMessageStored {
                content: format!("event {n}"),
                thinking: None,
                reasoning_parts: Vec::new(),
                message_id: None,
            })
            .await;
        }
        session
    }

    /// Puts every row of `sessions` back into the shape the previous version
    /// wrote: plain serde text, no links, at or below the conversion target.
    async fn demote(storage: &SqliteStorage, sessions: &[String]) {
        for session in sessions {
            let history = storage.get_history(session).await.unwrap();
            let events = storage
                .load_session_stream(session, None, None)
                .await
                .unwrap();
            let conn = storage.conn_for_test();
            let conn = conn.lock();
            for message in &history {
                for (n, part) in message.parts.iter().enumerate() {
                    conn.execute(
                        "UPDATE message_parts SET content_json = ?1 \
                         WHERE sort_order = ?2 AND message_id = \
                           (SELECT id FROM messages WHERE public_id = ?3)",
                        rusqlite::params![
                            serde_json::to_string(part).unwrap(),
                            n as i64,
                            message.id
                        ],
                    )
                    .unwrap();
                }
            }
            for event in &events {
                conn.execute(
                    "UPDATE event_journal SET payload_json = ?1 WHERE stream_seq = ?2",
                    rusqlite::params![
                        serde_json::to_string(&event.kind).unwrap(),
                        event.stream_seq
                    ],
                )
                .unwrap();
            }
        }
        let conn = storage.conn_for_test();
        let conn = conn.lock();
        conn.execute_batch(
            "DELETE FROM message_part_blobs; DELETE FROM event_blobs;
             UPDATE storage_maintenance SET value = 0
                 WHERE key IN ('parts_done', 'events_done');
             UPDATE storage_maintenance SET value = (SELECT MAX(id) FROM message_parts)
                 WHERE key = 'parts_target';
             UPDATE storage_maintenance SET value = (SELECT MAX(stream_seq) FROM event_journal)
                 WHERE key = 'events_target';",
        )
        .unwrap();
        let blobs: i64 = conn
            .query_row("SELECT COUNT(*) FROM content_blobs", [], |r| r.get(0))
            .unwrap();
        assert_eq!(blobs, 0, "demoting leaves no shared content");
    }

    fn copies(storage: &SqliteStorage, marker: &str) -> (i64, i64) {
        let conn = storage.conn_for_test();
        let conn = conn.lock();
        let inline = conn
            .query_row(
                "SELECT (SELECT COUNT(*) FROM message_parts WHERE instr(content_json, ?1) > 0) \
                      + (SELECT COUNT(*) FROM event_journal WHERE instr(payload_json, ?1) > 0)",
                [marker],
                |r| r.get(0),
            )
            .unwrap();
        let shared = conn
            .query_row(
                "SELECT COUNT(*) FROM content_blobs WHERE instr(content, ?1) = 1",
                [marker],
                |r| r.get(0),
            )
            .unwrap();
        (inline, shared)
    }

    #[tokio::test]
    async fn sessions_are_usable_before_conversion_starts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sessions.db");
        let (session, expected) = {
            let storage = open(&path).await;
            let session = fill(&storage, 3).await;
            let sessions = [session.clone()];
            let expected = snapshot(&storage, &sessions).await;
            demote(&storage, &sessions).await;
            (session, expected)
        };
        let storage = open(&path).await;
        let sessions = [session.clone()];
        assert_eq!(snapshot(&storage, &sessions).await, expected);
        assert_eq!(state(&storage, "parts_done"), 0);
        assert_eq!(state(&storage, "events_done"), 0);
        assert_eq!(count(&storage, "SELECT COUNT(*) FROM content_blobs"), 0);
        assert_consistent(&storage).await;
    }

    #[tokio::test]
    async fn conversion_removes_existing_duplicates() {
        let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
        let session = fill(&storage, 3).await;
        let sessions = [session.clone()];
        let expected = snapshot(&storage, &sessions).await;
        demote(&storage, &sessions).await;
        // Plain rows hold the 100 KiB result twice, in a part and an event.
        assert_eq!(copies(&storage, "RESULTMARK"), (2, 0));

        storage.run_maintenance_to_completion().await.unwrap();
        assert_eq!(copies(&storage, "RESULTMARK"), (0, 1));
        assert_eq!(copies(&storage, "REPLY"), (0, 1));
        assert_eq!(snapshot(&storage, &sessions).await, expected);
        assert_eq!(
            state(&storage, "parts_done"),
            state(&storage, "parts_target")
        );
        assert_eq!(
            state(&storage, "events_done"),
            state(&storage, "events_target")
        );
        assert_consistent(&storage).await;

        // A second pass converts nothing and changes nothing.
        let rows_before = count(
            &storage,
            "SELECT SUM(length(content_json)) FROM message_parts",
        );
        storage.run_maintenance_to_completion().await.unwrap();
        assert_eq!(
            count(
                &storage,
                "SELECT SUM(length(content_json)) FROM message_parts"
            ),
            rows_before
        );
        assert_eq!(snapshot(&storage, &sessions).await, expected);
    }

    #[tokio::test]
    async fn interrupted_conversion_resumes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sessions.db");
        let (session, expected) = {
            let storage = open(&path).await;
            let session = fill(&storage, 450).await;
            let sessions = [session.clone()];
            let expected = snapshot(&storage, &sessions).await;
            demote(&storage, &sessions).await;
            (session, expected)
        };
        let sessions = [session.clone()];
        let target = {
            let storage = open(&path).await;
            assert_eq!(
                storage.maintenance_step().await.unwrap(),
                MaintenanceState::Pending
            );
            let done = state(&storage, "parts_done");
            let target = state(&storage, "parts_target");
            assert!(done > 0 && done < target, "done {done}, target {target}");
            target
        };

        // Rows below the cursor, as the first step left them. The first
        // prompt starts with `U+001E`: interning it again would escape it twice.
        let storage = open(&path).await;
        let done = state(&storage, "parts_done");
        let converted: Vec<(i64, String)> = {
            let conn = storage.conn_for_test();
            let conn = conn.lock();
            conn.prepare("SELECT id, content_json FROM message_parts WHERE id <= ?1 ORDER BY id")
                .unwrap()
                .query_map([done], |r| Ok((r.get(0)?, r.get(1)?)))
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap()
        };
        assert!(converted[0].1.contains("\\u001e\\u001e"));
        storage.run_maintenance_to_completion().await.unwrap();
        assert_eq!(state(&storage, "parts_done"), target);
        let after: Vec<(i64, String)> = {
            let conn = storage.conn_for_test();
            let conn = conn.lock();
            conn.prepare("SELECT id, content_json FROM message_parts WHERE id <= ?1 ORDER BY id")
                .unwrap()
                .query_map([done], |r| Ok((r.get(0)?, r.get(1)?)))
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap()
        };
        assert_eq!(after, converted, "no converted row is converted again");
        assert_eq!(snapshot(&storage, &sessions).await, expected);
        assert_consistent(&storage).await;
    }

    #[tokio::test]
    async fn writes_during_conversion_are_kept() {
        let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
        let session = fill(&storage, 450).await;
        let sessions = [session.clone()];
        let expected = snapshot(&storage, &sessions).await;
        demote(&storage, &sessions).await;
        let target = state(&storage, "parts_target");
        let events_target = state(&storage, "events_target");

        assert_eq!(
            storage.maintenance_step().await.unwrap(),
            MaintenanceState::Pending
        );
        // Between two steps: a message with text that starts with `U+001E`, a
        // long result, and an event.
        let written = prompt_message(&session, "during", "\u{1e}during", 10_000);
        storage.add_message(&session, written).await.unwrap();
        storage
            .add_message(
                &session,
                tool_result_message(&session, "during-result", long_text("DURING", 2048), 10_001),
            )
            .await
            .unwrap();
        storage
            .append_durable(&new_durable(
                &session,
                AgentEventKind::AssistantMessageStored {
                    content: long_text("DURINGEVENT", 2048),
                    thinking: None,
                    reasoning_parts: Vec::new(),
                    message_id: None,
                },
            ))
            .await
            .unwrap();
        let ids: Vec<i64> = {
            let conn = storage.conn_for_test();
            let conn = conn.lock();
            conn.prepare("SELECT id FROM message_parts WHERE id > ?1")
                .unwrap()
                .query_map([target], |r| r.get(0))
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap()
        };
        assert_eq!(ids.len(), 2, "new parts sit above the target");
        let written_rows = snapshot(&storage, &sessions).await;

        storage.run_maintenance_to_completion().await.unwrap();
        assert_eq!(state(&storage, "parts_target"), target);
        assert_eq!(state(&storage, "events_target"), events_target);
        let after = snapshot(&storage, &sessions).await;
        assert_eq!(after, written_rows, "writes are present and unchanged");
        assert!(after.iter().any(|row| row.contains("during-result")));
        assert!(after.iter().any(|row| row.contains("DURINGEVENT")));
        assert!(after.iter().any(|row| row.contains("\\u{1e}during")));
        // The rows that existed before the writes read as they did.
        for row in &expected {
            assert!(
                after.contains(row),
                "row lost: {}",
                &row[..row.len().min(80)]
            );
        }
        assert_consistent(&storage).await;
    }

    #[tokio::test]
    async fn connection_reports_the_log_limit() {
        let dir = tempfile::tempdir().unwrap();
        let storage = open(&dir.path().join("sessions.db")).await;
        assert_eq!(pragma(&storage, "journal_size_limit"), 67_108_864);
    }

    #[tokio::test]
    async fn database_file_shrinks_after_a_large_session_is_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sessions.db");
        let storage = open(&path).await;
        assert_eq!(
            pragma(&storage, "auto_vacuum"),
            2,
            "a new file is incremental"
        );
        let session = new_session_id(&storage).await;
        // 50 MiB that no other session holds: 50 distinct results of 1 MiB.
        for n in 0..50 {
            storage
                .add_message(
                    &session,
                    tool_result_message(
                        &session,
                        &format!("big-{n}"),
                        long_text(&format!("BIG{n}"), 1024 * 1024),
                        n,
                    ),
                )
                .await
                .unwrap();
        }
        let _ =
            storage
                .conn_for_test()
                .lock()
                .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()));
        let before = std::fs::metadata(&path).unwrap().len();
        assert!(before > 50 * 1024 * 1024, "file is {before} bytes");

        storage.delete_session(&session).await.unwrap();
        storage.run_maintenance_to_completion().await.unwrap();
        let after = std::fs::metadata(&path).unwrap().len();
        assert!(
            before - after >= 40 * 1024 * 1024,
            "file went from {before} to {after} bytes"
        );
        assert_eq!(pragma(&storage, "freelist_count"), 0);
        assert_consistent(&storage).await;
    }

    #[tokio::test]
    async fn upgraded_database_returns_freed_space() {
        let fixture =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/phase0_session.db");
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sessions.db");
        std::fs::copy(&fixture, &path).unwrap();
        {
            // The fixture comes from an earlier version.
            let conn = Connection::open(&path).unwrap();
            let mode: i64 = conn
                .query_row("PRAGMA auto_vacuum", [], |r| r.get(0))
                .unwrap();
            assert_eq!(mode, 0);
        }
        let storage = open(&path).await;
        assert_eq!(pragma(&storage, "auto_vacuum"), 2, "upgrade adopts it");
        let session = new_session_id(&storage).await;
        for n in 0..8 {
            storage
                .add_message(
                    &session,
                    tool_result_message(
                        &session,
                        &format!("big-{n}"),
                        long_text(&format!("UP{n}"), 1024 * 1024),
                        n,
                    ),
                )
                .await
                .unwrap();
        }
        storage.delete_session(&session).await.unwrap();
        assert!(pragma(&storage, "freelist_count") > 0);
        storage.run_maintenance_to_completion().await.unwrap();
        assert_eq!(pragma(&storage, "freelist_count"), 0);
        assert_consistent(&storage).await;
    }

    async fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
        let started = std::time::Instant::now();
        while !done() {
            assert!(
                started.elapsed() < Duration::from_secs(5),
                "not reached within five seconds: {what}"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    #[tokio::test]
    async fn maintenance_task_stops_when_the_store_is_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let storage = SqliteStorage::connect(dir.path().join("sessions.db"))
            .await
            .unwrap();
        let task = storage
            .take_maintenance_task()
            .expect("file database has a task");
        drop(storage);
        tokio::time::timeout(Duration::from_secs(1), task)
            .await
            .expect("task ends within one second")
            .unwrap();
    }

    #[tokio::test]
    async fn maintenance_task_converts_without_being_called() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sessions.db");
        let (session, expected) = {
            let storage = open(&path).await;
            let session = fill(&storage, 450).await;
            let sessions = [session.clone()];
            let expected = snapshot(&storage, &sessions).await;
            demote(&storage, &sessions).await;
            (session, expected)
        };
        let storage = SqliteStorage::connect(path).await.unwrap();
        wait_for("conversion finished", || {
            state(&storage, "parts_done") == state(&storage, "parts_target")
                && state(&storage, "events_done") == state(&storage, "events_target")
        })
        .await;
        // Conversion frees pages; the task returns them and then goes idle.
        let mut idle = false;
        let started = std::time::Instant::now();
        while !idle {
            assert!(
                started.elapsed() < Duration::from_secs(5),
                "not idle within five seconds"
            );
            idle = storage.maintenance_step().await.unwrap() == MaintenanceState::Idle;
        }
        assert_eq!(pragma(&storage, "freelist_count"), 0);
        assert_eq!(snapshot(&storage, &[session]).await, expected);
        assert_consistent(&storage).await;
    }

    #[tokio::test]
    async fn deleting_a_session_wakes_the_maintenance_task() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sessions.db");
        let storage = SqliteStorage::connect(path).await.unwrap();
        let session = new_session_id(&storage).await;
        for n in 0..4 {
            storage
                .add_message(
                    &session,
                    tool_result_message(
                        &session,
                        &format!("big-{n}"),
                        long_text(&format!("WAKE{n}"), 1024 * 1024),
                        n,
                    ),
                )
                .await
                .unwrap();
        }
        // Adding messages does not wake the task: once it has started its
        // idle wait it stays parked for ten minutes unless woken.
        wait_for("task parked in its idle wait", || {
            storage.maintenance_idle_waits() >= 1
        })
        .await;
        let parked = storage.maintenance_idle_waits();
        storage.delete_session(&session).await.unwrap();
        assert!(
            pragma(&storage, "freelist_count") > 0,
            "the delete freed pages"
        );
        // Far below the ten-minute idle sleep, so only the wake can explain it.
        wait_for("free pages returned", || {
            pragma(&storage, "freelist_count") == 0
        })
        .await;
        wait_for("task woke and parked again", || {
            storage.maintenance_idle_waits() > parked
        })
        .await;
    }

    /// A step that fails half-way (here: on its first row update, after the
    /// content was interned) leaves rows, links, shared content and cursor as
    /// they were; the next run converts everything.
    #[tokio::test]
    async fn failed_step_changes_nothing() {
        let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
        let session = fill(&storage, 450).await;
        let sessions = [session.clone()];
        let expected = snapshot(&storage, &sessions).await;
        demote(&storage, &sessions).await;
        storage
            .conn_for_test()
            .lock()
            .execute_batch(
                "CREATE TEMP TRIGGER fail_part_update BEFORE UPDATE ON main.message_parts
                 BEGIN SELECT RAISE(ABORT, 'simulated failure'); END;",
            )
            .unwrap();

        assert!(storage.maintenance_step().await.is_err());
        assert_eq!(state(&storage, "parts_done"), 0);
        assert_eq!(count(&storage, "SELECT COUNT(*) FROM content_blobs"), 0);
        assert_eq!(
            count(&storage, "SELECT COUNT(*) FROM message_part_blobs"),
            0
        );
        assert_eq!(copies(&storage, "RESULTMARK"), (2, 0));
        assert_eq!(snapshot(&storage, &sessions).await, expected);
        assert_consistent(&storage).await;

        storage
            .conn_for_test()
            .lock()
            .execute_batch("DROP TRIGGER fail_part_update;")
            .unwrap();
        storage.run_maintenance_to_completion().await.unwrap();
        assert_eq!(copies(&storage, "RESULTMARK"), (0, 1));
        assert_eq!(snapshot(&storage, &sessions).await, expected);
        assert_consistent(&storage).await;
    }

    /// One step converts at most 4 MiB of stored text unless its first row
    /// alone is larger.
    #[tokio::test]
    async fn step_stays_within_the_byte_limit() {
        let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
        let session = new_session_id(&storage).await;
        for n in 0..3 {
            storage
                .add_message(
                    &session,
                    tool_result_message(
                        &session,
                        &format!("big-{n}"),
                        long_text(&format!("STEP{n}"), 1536 * 1024),
                        n,
                    ),
                )
                .await
                .unwrap();
        }
        // `demote` sets the event target from the journal, so it needs one.
        storage
            .append_durable(&new_durable(
                &session,
                AgentEventKind::AssistantMessageStored {
                    content: "small".into(),
                    thinking: None,
                    reasoning_parts: Vec::new(),
                    message_id: None,
                },
            ))
            .await
            .unwrap();
        demote(&storage, std::slice::from_ref(&session)).await;
        assert_eq!(
            storage.maintenance_step().await.unwrap(),
            MaintenanceState::Pending
        );
        let converted = count(
            &storage,
            "SELECT COALESCE(SUM(length(content)), 0) FROM content_blobs",
        );
        assert!(
            converted <= 4 * 1024 * 1024,
            "one step interned {converted} bytes"
        );
        assert_eq!(
            count(
                &storage,
                "SELECT COUNT(*) FROM content_blobs WHERE length(content) > 1000000"
            ),
            2
        );
        storage.run_maintenance_to_completion().await.unwrap();
        assert_eq!(
            count(
                &storage,
                "SELECT COUNT(*) FROM content_blobs WHERE length(content) > 1000000"
            ),
            3
        );
        assert_consistent(&storage).await;
    }

    fn schema_version(path: &Path) -> i64 {
        Connection::open(path)
            .unwrap()
            .query_row("PRAGMA schema_version", [], |r| r.get(0))
            .unwrap()
    }

    /// The one-time `VACUUM`: a failure (another connection holds the write
    /// lock) is not fatal and leaves the database as it was; the next attempt
    /// switches the file, and once switched no further `VACUUM` runs (a
    /// `VACUUM` raises the schema cookie).
    #[tokio::test]
    async fn one_time_vacuum_failure_is_not_fatal_and_runs_once() {
        let fixture =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/phase0_session.db");
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sessions.db");
        std::fs::copy(&fixture, &path).unwrap();

        let conn = Connection::open(&path).unwrap();
        conn.query_row("PRAGMA journal_mode=WAL", [], |_| Ok(()))
            .unwrap();
        conn.busy_timeout(Duration::from_millis(100)).unwrap();
        let tables = |conn: &Connection| -> i64 {
            conn.query_row("SELECT COUNT(*) FROM sqlite_master", [], |r| r.get(0))
                .unwrap()
        };
        let objects = tables(&conn);
        {
            let blocker = Connection::open(&path).unwrap();
            blocker.execute_batch("BEGIN IMMEDIATE;").unwrap();
            super::super::maintenance::adopt_incremental_vacuum(&conn, &path);
            let mode: i64 = conn
                .query_row("PRAGMA auto_vacuum", [], |r| r.get(0))
                .unwrap();
            assert_eq!(mode, 0, "a failed VACUUM leaves the mode");
            assert_eq!(tables(&conn), objects);
            blocker.execute_batch("ROLLBACK;").unwrap();
        }
        let before = schema_version(&path);
        super::super::maintenance::adopt_incremental_vacuum(&conn, &path);
        let mode: i64 = conn
            .query_row("PRAGMA auto_vacuum", [], |r| r.get(0))
            .unwrap();
        assert_eq!(mode, 2, "the next attempt switches the file");
        let switched = schema_version(&path);
        assert!(switched > before, "the VACUUM ran");
        drop(conn);

        // Opening the switched database again runs no VACUUM.
        drop(open(&path).await);
        let opened = schema_version(&path);
        drop(open(&path).await);
        assert_eq!(schema_version(&path), opened, "no VACUUM on a later open");
    }

    /// A file database whose rows are in the previous version's shape (so
    /// conversion has work), with no background task.
    async fn unconverted_file_database(path: &Path) -> (SqliteStorage, Vec<String>) {
        let storage = open(path).await;
        let session = fill(&storage, 3).await;
        let sessions = vec![session];
        demote(&storage, &sessions).await;
        (storage, sessions)
    }

    /// Steps until both conversion cursors have reached their targets, but
    /// not past it: the next step is the post-conversion `VACUUM`.
    async fn convert_only(storage: &SqliteStorage) {
        while state(storage, "parts_done") < state(storage, "parts_target")
            || state(storage, "events_done") < state(storage, "events_target")
        {
            storage.maintenance_step().await.unwrap();
        }
    }

    /// `PRAGMA optimize` can raise the schema cookie too (it may run
    /// `ANALYZE`); marking it as just run keeps the cookie a signal of
    /// `VACUUM` only.
    fn suppress_optimize(storage: &SqliteStorage) {
        *storage.maintenance.shared.last_optimize().lock() = Some(std::time::Instant::now());
    }

    fn compacted(storage: &SqliteStorage) -> Option<i64> {
        let conn = storage.conn_for_test();
        let conn = conn.lock();
        conn.query_row(
            "SELECT value FROM storage_maintenance WHERE key = 'compacted_after_conversion'",
            [],
            |r| r.get(0),
        )
        .ok()
    }

    /// The full `VACUUM` after conversion runs once, shrinks the database,
    /// and runs no more: not in later steps, not after a reopen.
    #[tokio::test]
    async fn converted_database_is_compacted_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sessions.db");
        let (storage, sessions) = unconverted_file_database(&path).await;
        let expected = snapshot(&storage, &sessions).await;

        convert_only(&storage).await;
        suppress_optimize(&storage);
        let pages = pragma(&storage, "page_count");
        let free = pragma(&storage, "freelist_count");
        assert!(free > 0, "conversion left free pages");
        let version = schema_version(&path);

        storage.maintenance_step().await.unwrap();
        assert_eq!(compacted(&storage), Some(1));
        assert!(
            schema_version(&path) > version,
            "a VACUUM ran (it raises the schema cookie)"
        );
        assert!(
            pragma(&storage, "page_count") < pages,
            "page count dropped from {pages}"
        );
        assert_eq!(pragma(&storage, "freelist_count"), 0);
        assert_eq!(pragma(&storage, "auto_vacuum"), 2, "mode is kept");
        assert_eq!(snapshot(&storage, &sessions).await, expected);
        assert_consistent(&storage).await;

        let done = schema_version(&path);
        storage.run_maintenance_to_completion().await.unwrap();
        assert_eq!(schema_version(&path), done, "no second VACUUM");
        drop(storage);
        let storage = open(&path).await;
        suppress_optimize(&storage);
        storage.run_maintenance_to_completion().await.unwrap();
        assert_eq!(schema_version(&path), done, "no VACUUM after a reopen");
        assert_eq!(compacted(&storage), Some(1));
    }

    /// A database with nothing to convert is marked done without a `VACUUM`.
    #[tokio::test]
    async fn fresh_database_skips_the_compaction() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sessions.db");
        let storage = open(&path).await;
        let session = new_session_id(&storage).await;
        storage
            .add_message(&session, prompt_message(&session, "p", "hello", 1))
            .await
            .unwrap();
        assert_eq!(state(&storage, "parts_target"), 0);
        assert_eq!(state(&storage, "events_target"), 0);
        assert_eq!(compacted(&storage), None);
        suppress_optimize(&storage);
        let version = schema_version(&path);

        storage.run_maintenance_to_completion().await.unwrap();
        assert_eq!(compacted(&storage), Some(1), "marked done");
        assert_eq!(schema_version(&path), version, "no VACUUM ran");
    }

    /// Holds the write lock of the file on another connection so that a
    /// `VACUUM` of `storage` fails with `SQLITE_BUSY`.
    fn block_writes(storage: &SqliteStorage, path: &Path) -> Connection {
        storage
            .conn_for_test()
            .lock()
            .busy_timeout(Duration::from_millis(100))
            .unwrap();
        let blocker = Connection::open(path).unwrap();
        blocker.execute_batch("BEGIN IMMEDIATE;").unwrap();
        blocker
    }

    /// A failed `VACUUM` is not fatal and is not recorded; the background
    /// task does not try again within its pause, an explicit run does.
    #[tokio::test]
    async fn failed_compaction_is_not_fatal_and_is_retried() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sessions.db");
        let (storage, sessions) = unconverted_file_database(&path).await;
        let expected = snapshot(&storage, &sessions).await;
        convert_only(&storage).await;
        suppress_optimize(&storage);
        let pages = pragma(&storage, "page_count");
        let version = schema_version(&path);

        let blocker = block_writes(&storage, &path);
        // The step may report the busy database from its later work; what
        // counts is that the database is as it was and the key is unset.
        let _ = storage.maintenance_step().await;
        assert_eq!(compacted(&storage), None, "a failed VACUUM is not recorded");
        assert_eq!(schema_version(&path), version);
        assert_eq!(pragma(&storage, "page_count"), pages);
        blocker.execute_batch("ROLLBACK;").unwrap();
        drop(blocker);

        // The lock is gone, but the pause of the step function still holds.
        storage.maintenance_step().await.unwrap();
        assert_eq!(compacted(&storage), None, "no hot retry within the pause");
        assert_eq!(schema_version(&path), version);

        // An explicit run retries at once.
        storage.run_maintenance_to_completion().await.unwrap();
        assert_eq!(compacted(&storage), Some(1));
        assert!(schema_version(&path) > version);
        assert!(pragma(&storage, "page_count") < pages);
        assert_eq!(snapshot(&storage, &sessions).await, expected);
        assert_consistent(&storage).await;
    }

    /// A failed `VACUUM` is tried again by the next open.
    #[tokio::test]
    async fn failed_compaction_is_retried_on_the_next_open() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sessions.db");
        let (storage, _) = unconverted_file_database(&path).await;
        convert_only(&storage).await;
        let blocker = block_writes(&storage, &path);
        let _ = storage.maintenance_step().await;
        assert_eq!(compacted(&storage), None);
        blocker.execute_batch("ROLLBACK;").unwrap();
        drop(blocker);
        drop(storage);

        let storage = open(&path).await;
        let version = schema_version(&path);
        storage.maintenance_step().await.unwrap();
        assert_eq!(compacted(&storage), Some(1));
        assert!(schema_version(&path) > version);
    }
    /// Writes two databases for a manual run of the `storage_report` example
    /// (task 10.6) into `QMT_REPORT_DIR`: `before.db`, 500 tool calls of 51 KB
    /// as the previous version stored them (result in the part and in the
    /// event, arguments in the part and in the event, 52 MiB), and `after.db`,
    /// the same data after `run_maintenance_to_completion`. Gated, writes
    /// nothing otherwise.
    #[tokio::test]
    async fn report_fixture_before_and_after_conversion() {
        let Ok(dir) = std::env::var("QMT_REPORT_DIR") else {
            return;
        };
        let dir = std::path::PathBuf::from(dir);
        // A fresh work file each run: one left by a previous run would hold
        // the same message ids.
        let scratch = tempfile::tempdir().unwrap();
        let work = scratch.path().join("work.db");
        let storage = open(&work).await;
        let session = new_session_id(&storage).await;
        for n in 0..500i64 {
            let call = format!("call-{n}");
            let arguments = serde_json::to_string(
                &serde_json::json!({"path": format!("src/file_{n}.rs"), "note": long_text(&format!("ARGS{n}"), 2048)}),
            )
            .unwrap();
            let result = long_text(&format!("RESULT{n}"), 51_000);
            storage
                .add_message(
                    &session,
                    stored_message(
                        &session,
                        &format!("result-{n}"),
                        ChatRole::User,
                        vec![MessagePart::ToolResult {
                            call_id: call.clone(),
                            content: vec![ToolResultPart::text(&result)],
                            is_error: false,
                            tool_name: Some("read".into()),
                            tool_arguments: Some(arguments.clone()),
                            compacted_at: None,
                        }],
                        n,
                    ),
                )
                .await
                .unwrap();
            for kind in [
                AgentEventKind::ToolCallStart {
                    tool_call_id: call.clone(),
                    tool_name: "read".into(),
                    arguments,
                },
                AgentEventKind::ToolCallEnd {
                    tool_call_id: call,
                    tool_name: "read".into(),
                    is_error: false,
                    result,
                    image_preview: None,
                },
            ] {
                storage
                    .append_durable(&new_durable(&session, kind))
                    .await
                    .unwrap();
            }
        }
        demote(&storage, std::slice::from_ref(&session)).await;
        let snapshot_to = |name: &str| {
            let conn = storage.conn_for_test();
            let conn = conn.lock();
            conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
                .unwrap();
            std::fs::copy(&work, dir.join(name)).unwrap();
        };
        // The demotion freed the shared content; the previous version's file
        // never held it.
        storage
            .conn_for_test()
            .lock()
            .execute_batch("VACUUM")
            .unwrap();
        snapshot_to("before.db");
        storage.run_maintenance_to_completion().await.unwrap();
        snapshot_to("after.db");
        assert_consistent(&storage).await;
    }
}

mod index_cleanup {
    use super::*;
    use crate::session::sqlite_storage::migrations::apply_migration_list;

    const DROPPED: [&str; 12] = [
        "idx_sessions_public_id",
        "idx_tasks_public_id",
        "idx_delegations_public_id",
        "idx_messages_public_id",
        "idx_session_execution_configs_session",
        "idx_dotagents_automation_bindings_session",
        "idx_intent_session",
        "idx_llm_configs_provider_model",
        "idx_knowledge_entries_scope",
        "idx_knowledge_consolidations_scope",
        "idx_progress_session",
        "idx_custom_models_provider",
    ];

    fn legacy_upgraded() -> Connection {
        let mut legacy = Connection::open_in_memory().unwrap();
        legacy.execute("PRAGMA foreign_keys = ON;", []).unwrap();
        legacy.execute_batch(LEGACY_BASELINE_SCHEMA).unwrap();
        legacy
            .execute_batch(
                "CREATE TABLE schema_migrations (
                     version TEXT PRIMARY KEY,
                     applied_at INTEGER NOT NULL
                 );
                 INSERT INTO schema_migrations (version, applied_at) VALUES ('0001_initial_reset', 0);",
            )
            .unwrap();
        apply_migrations(&mut legacy).expect("upgrade legacy baseline");
        legacy
    }

    fn fresh() -> Connection {
        let mut fresh = Connection::open_in_memory().unwrap();
        fresh.execute("PRAGMA foreign_keys = ON;", []).unwrap();
        apply_migrations(&mut fresh).expect("fresh install");
        fresh
    }

    /// Name, uniqueness, partial flag and `(column, collation)` key of an index.
    type IndexInfo = (String, bool, bool, Vec<(String, String)>);

    /// `(column, collation)` of the key of every index of `table`, with the
    /// index name, uniqueness and whether it is partial. Unique constraints
    /// appear as indexes too.
    fn indexes_of(conn: &Connection, table: &str) -> Vec<IndexInfo> {
        let list: Vec<(String, bool, bool)> = conn
            .prepare("SELECT name, \"unique\" <> 0, partial <> 0 FROM pragma_index_list(?1)")
            .unwrap()
            .query_map([table], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        list.into_iter()
            .map(|(name, unique, partial)| {
                let key = conn
                    .prepare(
                        "SELECT COALESCE(name, '<expr>'), coll FROM pragma_index_xinfo(?1) \
                         WHERE key = 1 ORDER BY seqno",
                    )
                    .unwrap()
                    .query_map([&name], |r| Ok((r.get(0)?, r.get(1)?)))
                    .unwrap()
                    .collect::<Result<_, _>>()
                    .unwrap();
                (name, unique, partial, key)
            })
            .collect()
    }

    /// No index repeats a unique constraint on the same columns, or the
    /// leading columns of another index of its table.
    fn assert_no_redundant_index(conn: &Connection, label: &str) {
        let tables: Vec<String> = conn
            .prepare(
                "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'",
            )
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        let mut offenders: Vec<String> = Vec::new();
        for table in tables {
            let indexes = indexes_of(conn, &table);
            for (name, unique, partial, key) in &indexes {
                if *partial || key.is_empty() {
                    continue;
                }
                for (other, other_unique, other_partial, other_key) in &indexes {
                    if other == name || *other_partial {
                        continue;
                    }
                    let covered = if *unique {
                        *other_unique && other_key == key
                    } else {
                        other_key.len() >= key.len() && other_key[..key.len()] == key[..]
                    };
                    if covered {
                        offenders.push(format!(
                            "{label}: index {name} on {table} is covered by {other}"
                        ));
                    }
                }
            }
        }
        assert!(offenders.is_empty(), "{}", offenders.join("\n"));
    }

    fn index_names(conn: &Connection) -> std::collections::BTreeSet<String> {
        conn.prepare("SELECT name FROM sqlite_master WHERE type = 'index'")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    /// Upgraded and fresh databases end in the same schema, triggers included,
    /// and none holds an index that repeats a constraint or a longer index.
    #[test]
    fn upgraded_schema_equals_fresh_schema() {
        let upgraded = legacy_upgraded();
        let fresh = fresh();
        let (up, fr) = (schema_snapshot(&upgraded), schema_snapshot(&fresh));
        assert!(
            fr.iter().any(|l| l.starts_with("trigger sessions_ai")),
            "the snapshot covers triggers"
        );
        assert_eq!(
            up.difference(&fr).collect::<Vec<_>>(),
            Vec::<&String>::new(),
            "present after upgrade only"
        );
        assert_eq!(
            fr.difference(&up).collect::<Vec<_>>(),
            Vec::<&String>::new(),
            "present on a fresh install only"
        );
        for (label, conn) in [("upgraded", &upgraded), ("fresh", &fresh)] {
            let names = index_names(conn);
            for dropped in DROPPED {
                assert!(!names.contains(dropped), "{label}: {dropped} still exists");
            }
            assert_no_redundant_index(conn, label);
        }
    }

    /// An index whose cover is missing stays; the others of the list go.
    #[test]
    fn index_without_its_cover_is_kept() {
        let before = MIGRATIONS
            .iter()
            .position(|m| m.version == "0047_drop_redundant_indexes")
            .unwrap();
        // A database that has every index of the list: the oldest schema
        // plus the steps before 0047.
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute("PRAGMA foreign_keys = ON;", []).unwrap();
        conn.execute_batch(LEGACY_BASELINE_SCHEMA).unwrap();
        conn.execute_batch(
            "CREATE TABLE schema_migrations (
                 version TEXT PRIMARY KEY,
                 applied_at INTEGER NOT NULL
             );
             INSERT INTO schema_migrations (version, applied_at) VALUES ('0001_initial_reset', 0);",
        )
        .unwrap();
        apply_migration_list(&mut conn, &MIGRATIONS[..before]).unwrap();
        // Every index of the list exists before the step.
        let names = index_names(&conn);
        for index in DROPPED {
            assert!(names.contains(index), "{index} exists before 0047");
        }
        // Without `idx_intent_session_id` nothing covers `idx_intent_session`.
        conn.execute_batch("DROP INDEX idx_intent_session_id;")
            .unwrap();
        apply_migration_list(&mut conn, MIGRATIONS).unwrap();
        let names = index_names(&conn);
        assert!(
            names.contains("idx_intent_session"),
            "uncovered index is kept"
        );
        for index in DROPPED.iter().filter(|n| **n != "idx_intent_session") {
            assert!(!names.contains(*index), "{index} is dropped");
        }
    }
}

// ══════════════════════════════════════════════════════════════════════
// Appending to a known session writes only the new event
// (session-storage-write-volume)
// ══════════════════════════════════════════════════════════════════════

mod append_row_changes {
    use super::*;

    /// Rows inserted, updated or deleted on the storage's connection so far,
    /// triggers included.
    fn total_changes(storage: &SqliteStorage) -> i64 {
        let conn = storage.conn_for_test();
        let conn = conn.lock();
        conn.query_row("SELECT total_changes()", [], |row| row.get(0))
            .unwrap()
    }

    fn relayed(session: &str, source_seq: i64) -> NewDurableEvent {
        let mut event = new_durable(session, AgentEventKind::Cancelled);
        event.origin = EventOrigin::Remote;
        event.source_node_id = Some("node-a".to_string());
        event.source_seq = Some(source_seq);
        event.session_seq = Some(source_seq);
        event
    }

    #[tokio::test]
    async fn second_event_of_a_session_changes_one_row() {
        let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
        let journal: &dyn EventJournal = &storage;
        journal
            .append_durable(&new_durable("s1", AgentEventKind::Cancelled))
            .await
            .unwrap();

        let before = total_changes(&storage);
        journal
            .append_durable(&new_durable("s1", AgentEventKind::Cancelled))
            .await
            .unwrap();
        assert_eq!(total_changes(&storage) - before, 1);
    }

    #[tokio::test]
    async fn first_event_of_a_session_registers_it() {
        let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
        let journal: &dyn EventJournal = &storage;
        // A session that is already known must not be disturbed.
        journal
            .append_durable(&new_durable("other", AgentEventKind::Cancelled))
            .await
            .unwrap();

        let before = total_changes(&storage);
        journal
            .append_durable(&new_durable("s1", AgentEventKind::Cancelled))
            .await
            .unwrap();
        assert_eq!(
            total_changes(&storage) - before,
            2,
            "the session key row and the event row"
        );
        let replay = journal.load_session_stream("s1", None, None).await.unwrap();
        assert_eq!(replay.len(), 1);
    }

    #[tokio::test]
    async fn relayed_event_of_a_known_session_changes_one_row() {
        let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
        let journal: &dyn EventJournal = &storage;
        journal
            .append_durable_from_source(&relayed("s1", 1))
            .await
            .unwrap()
            .expect("first relay persists");

        let before = total_changes(&storage);
        journal
            .append_durable_from_source(&relayed("s1", 2))
            .await
            .unwrap()
            .expect("second relay persists");
        assert_eq!(total_changes(&storage) - before, 1);
    }
}

/// `append_selection` compares with the session's binding and its last
/// recorded selection in the transaction that writes the event.
#[tokio::test]
async fn a_selection_is_recorded_only_while_current_and_new() {
    use querymt_agent_core::session::projection::SelectionRepeat::{SameBinding, SameEvent};

    let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
    let session = storage
        .create_session(None, None, None, None)
        .await
        .unwrap()
        .public_id;
    let mut bindings = Vec::new();
    for model in ["a", "b"] {
        let params = querymt::LLMParams::new().provider("mock").model(model);
        let config = storage.create_or_get_llm_config(&params).await.unwrap();
        bindings.push(SessionModelBinding {
            model_id: format!("mock/{model}"),
            provider: "mock".into(),
            model: model.into(),
            llm_config_id: config.id,
            provider_node_id: None,
        });
    }
    let [a, b] = [&bindings[0], &bindings[1]];
    let selection = |binding: &SessionModelBinding, limit, node: Option<&str>| {
        let mut event = new_durable(
            &session,
            AgentEventKind::ProviderChanged {
                provider: binding.provider.clone(),
                model: binding.model.clone(),
                config_id: binding.llm_config_id,
                context_limit: limit,
                provider_node_id: node.map(str::to_owned),
                model_id: None,
                compact_at: None,
            },
        );
        event.session_seq = None;
        event
    };
    let append = async |event: &NewDurableEvent, repeat| {
        let stored = storage.append_selection(event, repeat).await;
        stored.unwrap().is_some()
    };

    // No control state: only the repeat is checked.
    assert!(append(&selection(a, Some(1), None), SameEvent).await);
    assert!(!append(&selection(a, Some(1), None), SameEvent).await);
    assert!(!append(&selection(a, Some(2), None), SameBinding).await);
    assert!(append(&selection(a, Some(2), None), SameEvent).await);

    // Build runs `b`, plan runs `a`: the active mode's binding decides.
    let mut state = SessionControlState {
        revision: 1,
        active_mode: AgentMode::Build,
        reasoning_effort: None,
        effective_model: b.clone(),
        mode_models: HashMap::from([
            ("build".to_string(), b.clone()),
            ("plan".to_string(), a.clone()),
        ]),
    };
    let commit = storage.commit_session_control(&session, 0, &state);
    commit.await.unwrap();
    assert!(!append(&selection(a, Some(3), None), SameEvent).await);
    assert!(!append(&selection(b, Some(3), Some("node")), SameEvent).await);
    assert!(append(&selection(b, Some(3), None), SameEvent).await);
    state.revision = 2;
    state.active_mode = AgentMode::Plan;
    state.effective_model = a.clone();
    let commit = storage.commit_session_control(&session, 1, &state);
    commit.await.unwrap();
    assert!(!append(&selection(b, Some(4), None), SameEvent).await);
    assert!(append(&selection(a, Some(4), None), SameEvent).await);

    // Not a selection: refused.
    let other = new_durable(&session, AgentEventKind::Cancelled);
    assert!(storage.append_selection(&other, SameEvent).await.is_err());
}
