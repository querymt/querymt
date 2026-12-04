//! Session load snapshot payload (`querymt/sessionLoadSnapshot.v1`) and the
//! structured user prompt records served with loads and history pages.

use crate::accounting::AccountingSnapshot;
use crate::delegation_update::DelegationUpdateNotification;
use crate::protocol::{ContentBlock, CursorUpdate, SessionUpdate, SubagentUpdate};
use crate::runtime_status::SessionRuntimeStatus;
use crate::session::history::{HistoryInfo, SessionHistorySummary, TruncatedEntry};
use crate::session::views::AuditView;
use crate::stream_cursor::StreamCursor;
use serde::{Deserialize, Serialize};
use typeshare::typeshare;

#[typeshare]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct UserPromptRecord {
    pub message_id: String,
    /// Zero-based position in persisted message history; this is not an event sequence.
    #[typeshare(serialized_as = "number")]
    pub message_order: u64,
    #[typeshare(serialized_as = "number")]
    pub timestamp: i64,
    #[typeshare(serialized_as = "any")]
    pub blocks: Vec<ContentBlock>,
}

#[typeshare]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionLoadSnapshot {
    #[serde(rename = "runtimeStatus")]
    pub runtime_status: SessionRuntimeStatus,
    pub audit: AuditView,
    pub cursor: StreamCursor,
    /// Authoritative replacement accounting at `cursor`, reduced from the same
    /// audit events by the shared accounting reducer. Present even when
    /// historical replay is skipped or the context limit is unknown.
    #[typeshare(serialized_as = "AccountingSnapshot")]
    pub accounting: AccountingSnapshot,
    #[serde(rename = "delegationUpdates")]
    pub delegation_updates: Vec<DelegationUpdateNotification>,
    /// The latest ACP `subagent_update` of every child session the session
    /// created, including delegations still running. Same state as
    /// `delegationUpdates`, in the form `session/update` carries.
    #[serde(default, rename = "subagentUpdates")]
    #[typeshare(serialized_as = "any")]
    pub subagent_updates: Vec<SubagentUpdate>,
    /// For every delegation of the session that has a delegate tool call, no
    /// child session yet and has not ended, the latest `tool_call_update` that
    /// carries `_meta.querymt.delegation` (`delegationId`, `stage` `queued` or
    /// `executing`), in the form `session/update` carries. Empty when there is
    /// none. Snapshots written before this field existed decode as empty.
    #[serde(default, rename = "delegateToolCallUpdates")]
    #[typeshare(serialized_as = "any")]
    pub delegate_tool_call_updates: Vec<SessionUpdate>,
    /// The `cursor_update` of every position the returned events anchor, each
    /// announced once, with the ids history replay announces. The agent sends
    /// it only to a client that advertised `session.cursors`.
    #[serde(
        default,
        rename = "cursorUpdates",
        skip_serializing_if = "Vec::is_empty"
    )]
    #[typeshare(serialized_as = "any")]
    pub cursor_updates: Vec<CursorUpdate>,
    #[serde(
        default,
        rename = "userPrompts",
        skip_serializing_if = "Option::is_none"
    )]
    pub user_prompts: Option<Vec<UserPromptRecord>>,
    /// Present only for windowed loads: where the returned events sit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history: Option<HistoryInfo>,
    /// Present only for windowed loads: whole-session state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<SessionHistorySummary>,
    /// Present only for windowed loads that shortened tool content.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub truncated: Option<Vec<TruncatedEntry>>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn snapshot_json() -> serde_json::Value {
        json!({
            "runtimeStatus": { "phase": "idle", "active_run_id": null, "steerable": false,
                "pending_steering_count": 0, "queued_input_count": 0, "run_started_at_ms": null,
                "observation": { "availability": "live" } },
            "audit": { "session_id": "s1", "events": [], "tasks": [], "intent_snapshots": [],
                "decisions": [], "progress_entries": [], "artifacts": [], "delegations": [],
                "generated_at": "2026-01-01T00:00:00Z" },
            "cursor": { "local_seq": 0, "remote_seq_by_source": {} },
            "accounting": { "version": 1, "session": { "knownSubtotalUsd": 0.0,
                "completeTotalUsd": 0.0, "complete": true, "billing": "empty", "reasons": [],
                "pricedAttempts": 0, "excludedAttempts": 0, "unresolvedAttempts": 0,
                "incompleteAttempts": 0, "unaccountedGenerations": 0 }, "cycle": null },
            "delegationUpdates": []
        })
    }

    #[test]
    fn snapshot_without_delegate_tool_call_updates_decodes() {
        let snapshot: SessionLoadSnapshot =
            serde_json::from_value(snapshot_json()).expect("decodes without the key");
        assert!(snapshot.delegate_tool_call_updates.is_empty());
        assert!(snapshot.subagent_updates.is_empty());
    }

    #[test]
    fn delegate_tool_call_updates_round_trip_under_their_wire_name() {
        let mut json = snapshot_json();
        json["delegateToolCallUpdates"] = json!([{
            "sessionUpdate": "tool_call_update",
            "toolCallId": "t2",
            "_meta": { "querymt": { "delegation": { "delegationId": "d2", "stage": "queued" } } }
        }]);
        let snapshot: SessionLoadSnapshot = serde_json::from_value(json).expect("decodes");
        assert_eq!(snapshot.delegate_tool_call_updates.len(), 1);

        let encoded = serde_json::to_value(&snapshot).expect("encodes");
        let update = &encoded["delegateToolCallUpdates"][0];
        assert_eq!(update["toolCallId"], "t2");
        assert_eq!(update["_meta"]["querymt"]["delegation"]["stage"], "queued");
        // Always serialized, like `subagentUpdates`.
        let empty: SessionLoadSnapshot = serde_json::from_value(snapshot_json()).unwrap();
        assert_eq!(
            serde_json::to_value(&empty).unwrap()["delegateToolCallUpdates"],
            json!([])
        );
    }
}
