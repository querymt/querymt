//! Export functionality for agent trajectories in various formats.
//!
//! This module provides support for exporting agent session data to standardized
//! trajectory formats, enabling interoperability with other agent systems and
//! training pipelines.
//!
//! - [`atif`]: Agent Trajectory Interchange Format (ATIF v1.5)
//! - [`sft`]: SFT training data export (OpenAI chat / ShareGPT JSONL)
//! - [`turns`]: Shared turn materialization from event streams
//!
//! # Lossy by design
//!
//! Exports are **portable projections**, built from UI event streams rather
//! than canonical history. For item-aware (structured) turns they preserve
//! visible text, reasoning summaries, and tool call identities, but they
//! intentionally omit provider-only continuation state (encrypted reasoning,
//! signatures, opaque items) and cannot be used to restore complete
//! continuation. Authorized persistence (session storage) remains the only
//! lossless record.

pub mod atif;
pub mod sft;
pub mod turns;

pub use atif::{
    ATIF, ATIFBuilder, AtifAgent, AtifExportOptions, AtifFinalMetrics, AtifMetrics,
    AtifObservation, AtifObservationResult, AtifSource, AtifStep, AtifSubagentTrajectoryRef,
    AtifToolCall, AtifToolDefinition,
};

/// Export a session (including its child sessions) as ATIF, built from the
/// audit view of `view_store`.
pub async fn session_atif(
    view_store: &dyn crate::session::projection::ViewStore,
    session_id: &str,
    options: &AtifExportOptions,
) -> crate::session::error::SessionResult<ATIF> {
    let audit_view = view_store.get_audit_view(session_id, true).await?;
    Ok(ATIFBuilder::from_audit_view(&audit_view, options).build())
}

pub use sft::{SessionFilter, SftExportOptions, SftExportStats, SftFormat};
pub use turns::{SessionMeta, Turn, materialize_turns};

#[cfg(test)]
mod session_atif_tests {
    use super::*;
    use crate::session::projection::{EventJournal, NewDurableEvent, ViewStore};
    use crate::session::store::SessionStore;
    use querymt_agent_core::events::{AgentEventKind, EventOrigin, ExecutionMetrics};
    use querymt_agent_sqlite::session::sqlite_storage::SqliteStorage;

    fn ev(session_id: &str, kind: AgentEventKind) -> NewDurableEvent {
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

    /// Replace volatile values (journal timestamps, generated session ids) so
    /// the export can be compared with a checked-in golden file.
    fn normalize(atif: &ATIF, ids: &[(&str, &str)]) -> serde_json::Value {
        let mut text = atif.to_json().unwrap();
        for (id, label) in ids {
            text = text.replace(id, label);
        }
        let mut value: serde_json::Value = serde_json::from_str(&text).unwrap();
        fn mask(v: &mut serde_json::Value) {
            match v {
                serde_json::Value::Object(map) => {
                    for (k, child) in map.iter_mut() {
                        if k == "timestamp" && child.is_string() {
                            *child = serde_json::Value::String("<timestamp>".into());
                        } else {
                            mask(child);
                        }
                    }
                }
                serde_json::Value::Array(items) => items.iter_mut().for_each(mask),
                _ => {}
            }
        }
        mask(&mut value);
        value
    }

    async fn fixture() -> (SqliteStorage, String, String) {
        let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
        let parent = storage
            .create_session(Some("parent".into()), None, None, None)
            .await
            .unwrap()
            .public_id;
        let child = storage
            .create_session(Some("child".into()), None, Some(parent.clone()), None)
            .await
            .unwrap()
            .public_id;
        let journal: &dyn EventJournal = &storage;
        let metrics = ExecutionMetrics { steps: 1, turns: 1 };
        let events = vec![
            ev(
                &parent,
                AgentEventKind::ProviderChanged {
                    provider: "anthropic".into(),
                    model: "claude-opus-4-6".into(),
                    config_id: 1,
                    context_limit: Some(200_000),
                    provider_node_id: None,
                    model_id: None,
                    compact_at: None,
                },
            ),
            ev(
                &parent,
                AgentEventKind::PromptReceived {
                    slash_command: None,
                    content: "read test.rs".into(),
                    message_id: None,
                },
            ),
            ev(
                &parent,
                AgentEventKind::LlmRequestStart { message_count: 1 },
            ),
            ev(
                &parent,
                AgentEventKind::ToolCallStart {
                    tool_call_id: "call-1".into(),
                    tool_name: "read_tool".into(),
                    arguments: r#"{"path":"test.rs"}"#.into(),
                },
            ),
            ev(
                &parent,
                AgentEventKind::ToolCallEnd {
                    tool_call_id: "call-1".into(),
                    tool_name: "read_tool".into(),
                    is_error: false,
                    result: "fn main() {}".into(),
                    image_preview: None,
                },
            ),
            ev(
                &parent,
                AgentEventKind::AssistantMessageStored {
                    content: "It is an empty main.".into(),
                    thinking: None,
                    reasoning_parts: Vec::new(),
                    message_id: None,
                },
            ),
            ev(
                &parent,
                AgentEventKind::LlmRequestEnd {
                    usage: None,
                    tool_calls: 1,
                    finish_reason: Some(querymt::chat::FinishReason::Stop),
                    cost_usd: None,
                    cumulative_cost_usd: None,
                    context_tokens: 50,
                    metrics,
                    accounting: None,
                    prefix_change: None,
                    idle_secs: None,
                },
            ),
            ev(
                &child,
                AgentEventKind::PromptReceived {
                    slash_command: None,
                    content: "child task".into(),
                    message_id: None,
                },
            ),
            ev(
                &child,
                AgentEventKind::AssistantMessageStored {
                    content: "child done".into(),
                    thinking: None,
                    reasoning_parts: Vec::new(),
                    message_id: None,
                },
            ),
            ev(
                &child,
                AgentEventKind::LlmRequestEnd {
                    usage: None,
                    tool_calls: 0,
                    finish_reason: Some(querymt::chat::FinishReason::Stop),
                    cost_usd: None,
                    cumulative_cost_usd: None,
                    context_tokens: 10,
                    metrics: ExecutionMetrics::default(),
                    accounting: None,
                    prefix_change: None,
                    idle_secs: None,
                },
            ),
        ];
        for event in &events {
            journal.append_durable(event).await.unwrap();
        }
        (storage, parent, child)
    }

    fn options() -> AtifExportOptions {
        AtifExportOptions {
            agent_name: Some("golden".into()),
            agent_version: Some("0.0.0".into()),
            notes: Some("fixture".into()),
        }
    }

    // ── Journals written before `reduce-agent-harness-overhead` ─────────────

    fn selection() -> AgentEventKind {
        AgentEventKind::ProviderChanged {
            provider: "anthropic".into(),
            model: "claude-opus-4-6".into(),
            config_id: 1,
            context_limit: Some(200_000),
            provider_node_id: None,
            model_id: None,
            compact_at: None,
        }
    }

    fn progress(content: &str) -> AgentEventKind {
        AgentEventKind::ProgressRecorded {
            progress_entry: serde_json::from_value(serde_json::json!({
                "id": 1, "session_id": 1, "task_id": null, "kind": "tool_call",
                "content": content, "metadata": null,
                "created_at": "2026-01-01T00:00:00Z"
            }))
            .unwrap(),
        }
    }

    fn request_end(tool_calls: u32, usage_in: u32) -> AgentEventKind {
        AgentEventKind::LlmRequestEnd {
            usage: Some(querymt::Usage {
                input_tokens: usage_in,
                output_tokens: 20,
                reasoning_tokens: 0,
                cache_read: 0,
                cache_write: 0,
                cache_write_tiers: None,
            }),
            tool_calls,
            finish_reason: Some(querymt::chat::FinishReason::Stop),
            cost_usd: None,
            cumulative_cost_usd: None,
            context_tokens: u64::from(usage_in),
            metrics: ExecutionMetrics { steps: 1, turns: 1 },
            accounting: None,
            prefix_change: None,
            idle_secs: None,
        }
    }

    /// Two turns with a tool call each. `old_form` adds what sessions wrote
    /// before the change: a progress record per model response and per tool
    /// call, journaled snapshot events around the call, and a repeated
    /// `provider_changed` at every load.
    async fn session_journal(old_form: bool) -> (SqliteStorage, String) {
        let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
        let session = storage
            .create_session(Some("old".into()), None, None, None)
            .await
            .unwrap()
            .public_id;
        let mut kinds = vec![selection()];
        for turn in 0..2 {
            let call = format!("call-{turn}");
            if old_form && turn > 0 {
                kinds.push(selection());
            }
            kinds.push(AgentEventKind::PromptReceived {
                slash_command: None,
                content: format!("turn {turn}"),
                message_id: None,
            });
            kinds.push(AgentEventKind::LlmRequestStart { message_count: 1 });
            if old_form {
                kinds.push(progress("Received response with 1 tool call(s)"));
                kinds.push(AgentEventKind::ToolCallStart {
                    tool_call_id: call.clone(),
                    tool_name: "edit".into(),
                    arguments: r#"{"path":"a.rs"}"#.into(),
                });
                kinds.push(progress("Calling tool: edit"));
                kinds.push(AgentEventKind::SnapshotStart {
                    policy: "diff".into(),
                });
            } else {
                kinds.push(AgentEventKind::ToolCallStart {
                    tool_call_id: call.clone(),
                    tool_name: "edit".into(),
                    arguments: r#"{"path":"a.rs"}"#.into(),
                });
            }
            kinds.push(AgentEventKind::ToolCallEnd {
                tool_call_id: call,
                tool_name: "edit".into(),
                is_error: false,
                result: "ok".into(),
                image_preview: None,
            });
            if old_form {
                kinds.push(AgentEventKind::SnapshotEnd {
                    summary: Some("Files: 1".into()),
                });
            }
            kinds.push(AgentEventKind::AssistantMessageStored {
                content: format!("done {turn}"),
                thinking: None,
                reasoning_parts: Vec::new(),
                message_id: None,
            });
            kinds.push(request_end(1, 100 + turn));
        }
        let journal: &dyn EventJournal = &storage;
        for kind in kinds {
            journal.append_durable(&ev(&session, kind)).await.unwrap();
        }
        (storage, session)
    }

    #[tokio::test]
    async fn older_session_loads() {
        use crate::session::history_window::{LoadWindow, read_window, summarize_history};
        let (old, old_id) = session_journal(true).await;
        let (new, new_id) = session_journal(false).await;

        let old_read = read_window(&old, &old_id, None, None, 0, &LoadWindow::default())
            .await
            .unwrap();
        assert!(old_read.history.complete);
        let kinds: Vec<_> = old_read.events.iter().map(|e| e.kind.tag()).collect();
        for kind in ["progress_recorded", "snapshot_start", "snapshot_end"] {
            assert!(
                kinds.contains(&kind),
                "{kind} is read as written: {kinds:?}"
            );
        }
        // The conversation, tool calls and usage are what the session showed.
        let conversation = |read: &crate::session::history_window::WindowRead| {
            read.events
                .iter()
                .filter(|e| {
                    matches!(
                        e.kind,
                        AgentEventKind::PromptReceived { .. }
                            | AgentEventKind::ToolCallStart { .. }
                            | AgentEventKind::ToolCallEnd { .. }
                            | AgentEventKind::AssistantMessageStored { .. }
                            | AgentEventKind::LlmRequestEnd { .. }
                    )
                })
                .map(|e| serde_json::to_value(&e.kind).unwrap())
                .collect::<Vec<_>>()
        };
        let new_read = read_window(&new, &new_id, None, None, 0, &LoadWindow::default())
            .await
            .unwrap();
        assert_eq!(conversation(&old_read), conversation(&new_read));

        let old_summary = summarize_history(&old, &old_id, None, None).await.unwrap();
        let new_summary = summarize_history(&new, &new_id, None, None).await.unwrap();
        // Journal positions differ (the old form holds more rows); the
        // measurement itself does not.
        let mut old_usage = old_summary.summary.usage.clone();
        let mut new_usage = new_summary.summary.usage.clone();
        assert!(old_usage.context_position > new_usage.context_position);
        old_usage.context_position = None;
        new_usage.context_position = None;
        assert_eq!(old_usage, new_usage);
        let model = |pass: &crate::session::history_window::SummaryPass| {
            pass.summary
                .provider
                .as_ref()
                .map(|p| (p.provider.clone(), p.model.clone(), p.context_limit))
        };
        assert_eq!(model(&old_summary), model(&new_summary));
        assert_eq!(model(&old_summary).unwrap().1, "claude-opus-4-6");
    }

    #[tokio::test]
    async fn older_session_exports() {
        let (old, old_id) = session_journal(true).await;
        let (new, new_id) = session_journal(false).await;

        let old_atif = session_atif(&old as &dyn ViewStore, &old_id, &options())
            .await
            .unwrap();
        let new_atif = session_atif(&new as &dyn ViewStore, &new_id, &options())
            .await
            .unwrap();
        let old_json = normalize(&old_atif, &[(&old_id, "SESSION")]);
        let new_json = normalize(&new_atif, &[(&new_id, "SESSION")]);
        let steps = old_json["steps"].as_array().expect("steps");
        assert!(
            steps.iter().filter(|s| s["source"] == "user").count() == 2,
            "every turn is exported: {old_json}"
        );
        assert_eq!(old_json, new_json);

        async fn events(
            storage: &SqliteStorage,
            id: &str,
        ) -> Vec<querymt_agent_core::events::AgentEvent> {
            let journal: &dyn EventJournal = storage;
            journal
                .load_session_stream(id, None, None)
                .await
                .unwrap()
                .into_iter()
                .map(querymt_agent_core::events::AgentEvent::from)
                .collect()
        }
        let (old_turns, _) = materialize_turns(&events(&old, &old_id).await);
        let (new_turns, _) = materialize_turns(&events(&new, &new_id).await);
        assert_eq!(old_turns.len(), new_turns.len());
        assert_eq!(old_turns.len(), 2);
        assert_eq!(
            old_turns.iter().map(|t| t.tool_calls.len()).sum::<usize>(),
            2
        );
    }

    #[tokio::test]
    async fn session_atif_matches_previous_view_store_output() {
        let (storage, parent, child) = fixture().await;
        let view_store: &dyn ViewStore = &storage;
        let new = session_atif(view_store, &parent, &options()).await.unwrap();
        let actual = normalize(&new, &[(&parent, "PARENT"), (&child, "CHILD")]);

        let golden: serde_json::Value =
            serde_json::from_str(include_str!("testdata/session_atif_golden.json")).unwrap();
        assert_eq!(actual, golden);
    }
}
